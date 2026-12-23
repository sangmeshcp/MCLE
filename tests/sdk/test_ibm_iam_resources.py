# An access policy scoped by its resource attributes grants on that resource and no other.
# verifies(L2): ibm/iampolicymanagement: create_policy, create_v2_policy
# verifies(L2): ibm/resourcecontroller: get_resource_instance
# verifies(L2): ibm/kms: get_key, list_keys
# verifies(L2): ibm/secretsmanager: get_secret
# verifies(L2): ibm/cos: put_object, get_object
# verifies(L2): ibm/appconfiguration: get_environment, list_environments
# verifies(L2): ibm/codeengine: get_app
from contextlib import contextmanager

import pytest
import requests

from conftest import start

ACCOUNT = "6d636c65000000000000000000000000"
KMS = "us-south.kms.cloud.ibm.com"
CE = "api.us-south.codeengine.cloud.ibm.com"
# A COS path alone is also an Amazon S3 path.
COS = "s3.us-south.cloud-object-storage.appdomain.cloud"


def ok(r):
    assert r.status_code < 300, r.text
    return r


def bearer(url, key):
    r = ok(requests.post(f"{url}/identity/token", data={
        "grant_type": "urn:ibm:params:oauth:grant-type:apikey", "apikey": key})).json()
    return {"authorization": f"Bearer {r['access_token']}"}


class World:
    """Two of each resource, `a` and `b`, and a service ID that holds only the test's policy."""

    def __init__(self, url):
        self.url = url
        admin = self.admin = bearer(url, "admin-key")
        sid = ok(requests.post(f"{url}/v1/serviceids/", headers=admin,
                               json={"account_id": ACCOUNT, "name": "probe"})).json()
        self.me = sid["iam_id"]
        key = ok(requests.post(f"{url}/v1/apikeys", headers=admin, json={
            "name": "probe", "iam_id": self.me, "account_id": ACCOUNT})).json()["apikey"]
        self.user = bearer(url, key)
        self.ids = {}
        for n in "ab":
            self.ids["instance", n] = self.instance(f"i-{n}", "lite", group=f"rg-{n}",
                                                    region={"a": "us-south", "b": "eu-de"}[n])["guid"]
            for kind, plan in [("kms", "kms-tiered-pricing"), ("sm", "secrets-manager-trial")]:
                self.ids[kind, n] = self.instance(f"{kind}-{n}", plan, group=f"rg-{n}")["guid"]
            cos = self.instance(f"cos-{n}", "standard", target="crn:v1:bluemix:public:globalcatalog::::"
                                "deployment:cloud-object-storage-standard-global", group=f"rg-{n}")
            self.ids["cos", n] = cos["guid"]
            ok(requests.put(f"{url}/bkt-{n}", headers={**admin, "Host": COS, "ibm-service-instance-id": cos["id"]}))
            ok(requests.put(f"{url}/bkt-{n}/o", headers={**admin, "Host": COS}, data=b"x"))
            h = {**admin, "Host": KMS, "bluemix-instance": self.ids["kms", n]}
            self.ids["key", n] = ok(requests.post(f"{url}/api/v2/keys", headers=h, json={
                "metadata": {"collectionType": "application/vnd.ibm.kms.key+json", "collectionTotal": 1},
                "resources": [{"name": f"key-{n}", "type": "application/vnd.ibm.kms.key+json"}]})).json()["resources"][0]["id"]
            h = {**admin, "Host": f"{self.ids['sm', n]}.us-south.secrets-manager.appdomain.cloud"}
            self.ids["secret", n] = ok(requests.post(f"{url}/api/v2/secrets", headers=h, json={
                "secret_type": "arbitrary", "name": f"secret-{n}", "payload": "p"})).json()["id"]
            guid = self.ids["ac", n] = f"00000000-0000-0000-0000-00000000000{n}"
            ok(requests.post(f"{url}/apprapp/feature/v1/instances/{guid}/environments", headers=admin,
                             json={"name": "Prod", "environment_id": "prod"}))
            project = self.ids["ce", n] = ok(requests.post(f"{url}/v2/projects", headers={**admin, "Host": CE},
                                                           json={"name": f"p-{n}"})).json()["id"]
            ok(requests.post(f"{url}/v2/projects/{project}/apps", headers={**admin, "Host": CE},
                             json={"name": "web", "image_reference": "icr.io/x/y"}))

    def instance(self, name, plan, group, region="us-south", target=None):
        return ok(requests.post(f"{self.url}/v2/resource_instances", headers=self.admin, json={
            "name": name, "target": target or region, "resource_group": group, "resource_plan_id": plan})).json()

    def policy(self, attributes, role="Viewer", **extra):
        attributes = [{"name": "accountId", "value": ACCOUNT},
                      *[{"name": k, "value": v} if isinstance(v, str) else {"name": k, **v}
                        for k, v in attributes.items()]]
        role = f"crn:v1:bluemix:public:iam::::role:{role}"
        if extra:
            # Conditions exist only in the v2 form.
            body = {"type": "access",
                    "subject": {"attributes": [{"key": "iam_id", "value": self.me}]},
                    "control": {"grant": {"roles": [{"role_id": role}]}},
                    "resource": {"attributes": [{"key": a["name"], "value": a["value"]} for a in attributes]},
                    **extra}
        else:
            body = {"type": "access", "subjects": [{"attributes": [{"name": "iam_id", "value": self.me}]}],
                    "roles": [{"role_id": role}], "resources": [{"attributes": attributes}]}
        version = "v2" if extra else "v1"
        ok(requests.post(f"{self.url}/{version}/policies", headers={**self.admin, "Host": "iam.cloud.ibm.com"}, json=body))
        ok(requests.post(f"{self.url}/_mcle/iam/mode", json={"mode": "enforce"}))

    def get(self, what, n):
        u, h, i = self.url, dict(self.user), self.ids
        if what == "instance":
            return requests.get(f"{u}/v2/resource_instances/{i['instance', n]}", headers=h)
        if what == "object":
            h["Host"] = COS
            return requests.get(f"{u}/bkt-{n}/o", headers=h)
        if what == "key":
            h.update({"Host": KMS, "bluemix-instance": i["kms", n]})
            return requests.get(f"{u}/api/v2/keys/{i['key', n]}", headers=h)
        if what == "secret":
            h["Host"] = f"{i['sm', n]}.us-south.secrets-manager.appdomain.cloud"
            return requests.get(f"{u}/api/v2/secrets/{i['secret', n]}", headers=h)
        if what == "environment":
            return requests.get(f"{u}/apprapp/feature/v1/instances/{i['ac', n]}/environments/prod", headers=h)
        h["Host"] = CE
        return requests.get(f"{u}/v2/projects/{i['ce', n]}/apps/web", headers=h)


@contextmanager
def world():
    server = start()
    url = next(server)
    try:
        yield World(url)
    finally:
        next(server, None)


# what to get, the policy's service, and the attributes that pick out `a`
CASES = {
    "instance": ("instance", "resource-controller", lambda i: {"serviceInstance": i["instance", "a"]}),
    "instance-id": ("instance", "resource-controller", lambda i: {"resource": i["instance", "a"]}),
    "resource-group": ("instance", "resource-controller", lambda i: {"resourceGroupId": "rg-a"}),
    "region": ("instance", "resource-controller", lambda i: {"region": "us-south"}),
    "cos-instance": ("object", "cloud-object-storage", lambda i: {"serviceInstance": i["cos", "a"]}),
    "cos-bucket": ("object", "cloud-object-storage",
                   lambda i: {"resourceType": "bucket", "resource": "bkt-a"}),
    "cos-match": ("object", "cloud-object-storage",
                  lambda i: {"resource": {"value": "*-a", "operator": "stringMatch"}}),
    "kms-instance": ("key", "kms", lambda i: {"serviceInstance": i["kms", "a"]}),
    "kms-key": ("key", "kms", lambda i: {"resourceType": "key", "resource": i["key", "a"]}),
    "secrets-instance": ("secret", "secrets-manager", lambda i: {"serviceInstance": i["sm", "a"]}),
    "secret": ("secret", "secrets-manager",
               lambda i: {"resourceType": "secret", "resource": i["secret", "a"]}),
    "secret-group-of-instance": ("secret", "secrets-manager", lambda i: {"resourceGroupId": "rg-a"}),
    "appconfig-instance": ("environment", "apprapp", lambda i: {"serviceInstance": i["ac", "a"]}),
    "codeengine-project": ("app", "codeengine", lambda i: {"serviceInstance": i["ce", "a"]}),
}


@pytest.mark.parametrize("case", CASES)
def test_attributes_pick_out_one_resource(case):
    what, service, attributes = CASES[case]
    with world() as w:
        w.policy({"serviceName": service, **attributes(w.ids)}, role="Manager")
        r = w.get(what, "a")
        assert r.status_code == 200, r.text
        assert w.get(what, "b").status_code == 403


@pytest.mark.parametrize("what, service", sorted({(c[0], c[1]) for c in CASES.values()}))
def test_a_service_wide_policy_reaches_every_resource(what, service):
    with world() as w:
        w.policy({"serviceName": service}, role="Manager")
        for n in "ab":
            r = w.get(what, n)
            assert r.status_code == 200, r.text


@pytest.mark.parametrize("attributes, extra, named", [
    ({"vpcId": "v"}, {}, "attribute vpcId"),
    ({"serviceInstance": {"value": "x", "operator": "stringNotEquals"}}, {}, "attribute serviceInstance"),
    ({}, {"rule": {"key": "{{environment.attributes.current_time}}", "operator": "timeLessThan",
                   "value": "00:00:00+00:00"}}, "policy rule"),
])
def test_what_cannot_be_judged_grants_nothing_and_is_named(attributes, extra, named):
    with world() as w:
        w.policy({"serviceName": "resource-controller", **attributes}, role="Administrator", **extra)
        r = w.get("instance", "a")
        assert r.status_code == 403, r.text
        out = ok(requests.get(f"{w.url}/_mcle/iam/explain",
                              params={"request_id": r.headers["x-request-id"]})).json()["outcome"]
        assert named in out["decision"]["reason"], out


def test_audit_mode_blocks_nothing_and_an_editor_cannot_write_policies():
    with world() as w:
        w.policy({"vpcId": "v"}, role="Editor")
        ok(requests.post(f"{w.url}/_mcle/iam/mode", json={"mode": "audit"}))
        assert w.get("instance", "b").status_code == 200
        w.policy({"serviceName": "iam"}, role="Editor")
        r = requests.post(f"{w.url}/v1/policies", headers=w.user, json={})
        assert r.status_code == 403, r.text


def test_a_restriction_on_one_bucket_still_applies():
    with world() as w:
        zone = ok(requests.post(f"{w.url}/v1/zones", headers=w.admin, json={
            "name": "z", "account_id": ACCOUNT, "addresses": [{"type": "ipAddress", "value": "203.0.113.9"}]})).json()
        ok(requests.post(f"{w.url}/v1/rules", headers=w.admin, json={
            "contexts": [{"attributes": [{"name": "networkZoneId", "value": zone["id"]}]}],
            "resources": [{"attributes": [{"name": "accountId", "value": ACCOUNT},
                                          {"name": "serviceName", "value": "cloud-object-storage"},
                                          {"name": "serviceInstance", "value": w.ids["cos", "a"]}]}],
            "enforcement_mode": "enabled"}))
        ok(requests.post(f"{w.url}/_mcle/iam/mode", json={"mode": "enforce"}))
        assert requests.get(f"{w.url}/bkt-a/o", headers={**w.admin, "Host": COS}).status_code == 403
        assert requests.get(f"{w.url}/bkt-b/o", headers={**w.admin, "Host": COS}).status_code == 200


@pytest.mark.parametrize("granted", "ab")
def test_a_key_ring_id_two_instances_share_is_nobodys(granted):
    """Nothing the evaluator sees says which instance `both` is in, whichever holds the grant."""
    with world() as w:
        def ring(method, name, n, headers):
            h = {**headers, "Host": KMS, "bluemix-instance": w.ids["kms", n]}
            return requests.request(method, f"{w.url}/api/v2/key_rings/{name}", headers=h)

        ok(ring("POST", "both", "a", w.admin))
        ok(ring("POST", "both", "b", w.admin))
        ok(ring("POST", "mine", granted, w.admin))
        w.policy({"serviceName": "kms", "serviceInstance": w.ids["kms", granted]}, role="Manager")
        other = "a" if granted == "b" else "b"
        assert ring("DELETE", "both", other, w.user).status_code == 403
        assert ring("DELETE", "both", granted, w.user).status_code == 403
        # A new ring goes where the header says, whatever another instance already holds.
        assert ring("POST", "mine", other, w.user).status_code == 403
        ok(ring("DELETE", "mine", granted, w.user))
