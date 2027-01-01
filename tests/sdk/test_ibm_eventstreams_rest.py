# verifies(L1): ibm/eventstreams: produce_record
"""The Event Streams admin REST and REST producer APIs, at the `kafka_http_url` of an instance.
IBM's client for the admin API is used in test_ibm_go_clients.py and none covers the producer, so these
are plain HTTP calls; the topics are read over Kafka."""
import requests
from conftest import start
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2
from kafka import KafkaAdminClient, KafkaConsumer
from test_ibm_iam_resources import ACCOUNT, bearer, ok


def instance(url, ca, name):
    auth = IAMAuthenticator("admin-key", url=url, disable_ssl_verification=True)
    rc = ResourceControllerV2(authenticator=auth)
    rc.set_service_url(url)
    rc.set_http_config({"verify": ca})
    inst = rc.create_resource_instance(name=name, target="us-south", resource_group="rg-es",
                                       resource_plan_id="messagehub-standard").get_result()
    creds = rc.create_resource_key(name=f"{name}-key", source=inst["id"]).get_result()["credentials"]
    return inst, creds


def test_topics_and_records(mcle_https):
    url, ca = mcle_https
    inst, creds = instance(url, ca, "rest-events")
    admin_url = creds["kafka_admin_url"]
    assert admin_url == creds["kafka_http_url"] and inst["guid"] in admin_url
    s = requests.Session()
    # The instance's own host, sent to MCLE's address.
    s.headers.update({"authorization": f"Bearer {creds['apikey']}", "host": admin_url.removeprefix("https://")})

    def call(method, path, status, **kw):
        r = s.request(method, url + path, verify=ca, **kw)
        assert r.status_code == status, (r.status_code, r.text)
        return r.json() if r.content else None

    call("POST", "/admin/topics", 202, json={"name": "rest-orders", "partitions": 2,
                                             "configs": [{"name": "retention.ms", "value": "3600000"}]})
    call("POST", "/admin/topics", 422, json={"name": "rest-orders"})
    call("POST", "/admin/topics", 422, json={"name": "rest orders"})
    call("POST", "/admin/topics", 422, json={"name": "rest-other", "configs": [{"name": "no.such", "value": "1"}]})
    got = call("GET", "/admin/topics/rest-orders", 200)
    assert (got["partitions"], got["retentionMs"], got["cleanupPolicy"]) == (2, 3600000, "delete")
    assert [t["name"] for t in call("GET", "/admin/topics?topic_filter=rest-*", 200)] == ["rest-orders"]

    call("PATCH", "/admin/topics/rest-orders", 422, json={"new_total_partition_count": 1})
    call("PATCH", "/admin/topics/rest-orders", 422, json={"new_total_partition_count": 4,
                                                          "configs": [{"name": "no.such", "value": "1"}]})
    assert call("GET", "/admin/topics/rest-orders", 200)["partitions"] == 2
    call("PATCH", "/admin/topics/rest-orders", 202, json={
        "new_total_partition_count": 3, "configs": [{"name": "cleanup.policy", "value": "compact"},
                                                    {"name": "retention.ms", "reset_to_default": True}]})
    got = call("GET", "/admin/topics/rest-orders", 200)
    assert (got["partitions"], got["cleanupPolicy"], got["retentionMs"]) == (3, "compact", 604800000)

    sent = call("POST", "/v2/topics/rest-orders/records", 202, json={
        "key": {"type": "text", "data": "k1"}, "value": {"type": "json", "data": {"n": 1}},
        "headers": [{"name": "colour", "value": "YmxhY2s="}]})["metadata"]
    call("POST", "/v2/topics/rest-orders/records", 400, json={"value": {"type": "avro", "data": "x"}})
    call("POST", "/v2/topics/absent/records", 404, json={"value": {"type": "text", "data": "x"}})

    # The same topic and record over the Kafka protocol.
    login = dict(bootstrap_servers=creds["kafka_brokers_sasl"], security_protocol="SASL_SSL",
                 sasl_mechanism="PLAIN", sasl_plain_username="token", sasl_plain_password=creds["apikey"],
                 ssl_cafile=ca)
    kafka = KafkaAdminClient(**login)
    assert "rest-orders" in kafka.list_topics()
    consumer = KafkaConsumer("rest-orders", auto_offset_reset="earliest", consumer_timeout_ms=5000, **login)
    record = next(consumer)
    assert (record.key, record.value, record.partition, record.headers) == (
        b"k1", b'{"n":1}', sent["partition"], [("colour", b"black")])
    consumer.close()
    kafka.close()

    call("DELETE", "/admin/topics/rest-orders", 202)
    call("GET", "/admin/topics/rest-orders", 404)
    call("DELETE", "/admin/topics/rest-orders", 404)

    s.headers["host"] = "00000000-0000-0000-0000-000000000000.svc01.us-south.eventstreams.cloud.ibm.com"
    call("GET", "/admin/topics", 404)


def grant(url, admin, iam_id, role, instance_id, topic=None):
    attributes = [{"name": "accountId", "value": ACCOUNT}, {"name": "serviceName", "value": "messagehub"},
                  {"name": "serviceInstance", "value": instance_id}]
    if topic:
        attributes += [{"name": "resourceType", "value": "topic"}, {"name": "resource", "value": topic}]
    ok(requests.post(f"{url}/v1/policies", headers=admin, json={
        "type": "access", "subjects": [{"attributes": [{"name": "iam_id", "value": iam_id}]}],
        "roles": [{"role_id": f"crn:v1:bluemix:public:iam::::serviceRole:{role}"}],
        "resources": [{"attributes": attributes}]}))


def test_topic_permissions_under_enforce():
    for url in start():
        admin = bearer(url, "admin-key")
        rc = ResourceControllerV2(authenticator=IAMAuthenticator("admin-key", url=url))
        rc.set_service_url(url)
        guid = rc.create_resource_instance(name="events", target="us-south", resource_group="rg-es",
                                           resource_plan_id="messagehub-standard").get_result()["guid"]
        host = f"{guid}.svc01.us-south.eventstreams.cloud.ibm.com"

        def caller(name, role, topic=None):
            sid = ok(requests.post(f"{url}/v1/serviceids/", headers=admin, json={
                "account_id": ACCOUNT, "name": name})).json()
            key = ok(requests.post(f"{url}/v1/apikeys", headers=admin, json={
                "name": name, "iam_id": sid["iam_id"], "account_id": ACCOUNT})).json()["apikey"]
            grant(url, admin, sid["iam_id"], role, guid, topic)
            return {**bearer(url, key), "host": host}

        manager, writer, reader = caller("manager", "Manager"), caller("writer", "Writer", "orders"), caller("reader", "Reader")
        ok(requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}))
        record = {"value": {"type": "text", "data": "x"}}
        ok(requests.post(f"{url}/admin/topics", headers=manager, json={"name": "orders"}))
        ok(requests.post(f"{url}/admin/topics", headers=manager, json={"name": "audit"}))
        ok(requests.post(f"{url}/v2/topics/orders/records", headers=writer, json=record))
        ok(requests.get(f"{url}/admin/topics/orders", headers=reader))
        for method, path, who, body in [
                ("POST", "/v2/topics/audit/records", writer, record),
                ("POST", "/v2/topics/orders/records", reader, record),
                ("DELETE", "/admin/topics/orders", writer, None),
                ("DELETE", "/admin/topics/orders", reader, None),
                ("POST", "/admin/topics", reader, {"name": "more"})]:
            r = requests.request(method, url + path, headers=who, json=body)
            assert r.status_code == 403, (method, path, r.status_code, r.text)
