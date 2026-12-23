# verifies(L2): oci/identity: CreatePolicy, CreateCompartment
"""A grant in a compartment reaches what is in it and below it, and nothing beside it."""
import io

import oci
import pytest
import requests

from conftest import start
from test_oci_iam import M, TENANCY, signer

# name, collection, create body (without compartmentId)
TABLE = [
    ("vcn", "/20160918/vcns", {"cidrBlock": "10.0.0.0/16"}),
    ("senders", "/20170907/senders", {"emailAddress": "$name@send.example"}),
    ("emailDomains", "/20170907/emailDomains", {"name": "$name.send.example"}),
    ("suppressions", "/20170907/suppressions", {"emailAddress": "$name@gone.example"}),
    ("stream", "/20180418/streams", {"name": "s", "partitions": 1}),
    ("streampool", "/20180418/streampools", {"name": "p"}),
    ("queue", "/20210201/queues", {"displayName": "q"}),
    ("vault", "/20180608/vaults", {"displayName": "v", "vaultType": "DEFAULT"}),
    ("application", "/20181201/applications", {"displayName": "a", "subnetIds": ["$subnet"]}),
    ("topic", "/20181201/topics", {"name": "t"}),
    ("loggroup", "/20200531/logGroups", {"displayName": "g"}),
    ("volume", "/20160918/volumes", {"availabilityDomain": "AD-1", "sizeInGBs": 50}),
    ("dbsystem", "/20190415/dbSystems", {"displayName": "m", "shapeName": "MySQL.VM.Standard.E4.1.8GB",
                                         "subnetId": "$subnet", "adminUsername": "admin", "adminPassword": "Passw0rd!x"}),
    ("autonomous", "/20160918/autonomousDatabases", {"dbName": "db", "adminPassword": "Passw0rd!xyz",
                                                     "cpuCoreCount": 1, "dataStorageSizeInTBs": 1}),
    ("cluster", "/20180222/clusters", {"name": "c", "vcnId": "$vcn", "kubernetesVersion": "v1.32.1"}),
    ("loadbalancer", "/20170115/loadBalancers", {"displayName": "lb", "shapeName": "100Mbps", "subnetIds": ["$subnet"]}),
    ("zone", "/20180115/zones", {"name": "$name.example.com", "zoneType": "PRIMARY"}),
    ("rule", "/20181201/rules", {"displayName": "r", "condition": "{}", "isEnabled": True, "actions": {"actions": []}}),
    ("table", "/20190828/tables", {"name": "t", "ddlStatement": "CREATE TABLE t(id STRING, PRIMARY KEY(id))",
                                   "tableLimits": {"maxReadUnits": 1, "maxWriteUnits": 1, "maxStorageInGBs": 1}}),
    ("repository", "/20160918/container/repositories", {"displayName": "$name"}),
    ("gateway", "/20190501/gateways", {"displayName": "g", "endpointType": "PUBLIC", "subnetId": "$subnet"}),
    ("alarm", "/20180401/alarms", {"displayName": "al", "metricCompartmentId": "c", "namespace": "n",
                                   "query": "M[1m].sum() > 0", "severity": "INFO", "destinations": ["d"], "isEnabled": True}),
]


class Tenant:
    def __init__(self, url, tmp_path):
        self.url = url
        cfg, self.admin = signer(tmp_path, "ocid1.user.oc1..admin")
        self.cfg, self.tmp = cfg, tmp_path
        self.idc = oci.identity.IdentityClient(cfg, signer=self.admin, service_endpoint=url)

    def compartment(self, parent, name):
        return self.idc.create_compartment(M.CreateCompartmentDetails(compartment_id=parent, name=name, description="d")).data.id

    def principal(self, name, *statements, attached=TENANCY):
        user = self.idc.create_user(M.CreateUserDetails(compartment_id=TENANCY, name=name, description="d")).data
        group = self.idc.create_group(M.CreateGroupDetails(compartment_id=TENANCY, name=name, description="d")).data
        self.idc.add_user_to_group(M.AddUserToGroupDetails(user_id=user.id, group_id=group.id))
        self.idc.create_policy(M.CreatePolicyDetails(
            compartment_id=attached, name=name, description="d",
            statements=[s.format(group=name) for s in statements]))
        return signer(self.tmp, user.id)


def enforce(url, mode="enforce"):
    requests.post(f"{url}/_mcle/iam/mode", json={"mode": mode}).raise_for_status()


@pytest.fixture(scope="module")
def world(tmp_path_factory):
    for url in start():
        t = Tenant(url, tmp_path_factory.mktemp("keys"))
        app = t.compartment(TENANCY, "app")
        child = t.compartment(app, "child")
        other = t.compartment(TENANCY, "other")
        yield t, {"app": app, "child": child, "other": other}


def ok(response):
    assert response.status_code < 300, response.text
    return response.json()


def create(t, collection, body, compartment):
    made = requests.post(f"{t.url}{collection}", json={**body, "compartmentId": compartment}, auth=t.admin)
    assert made.status_code < 300, made.text
    if made.text and "id" in made.json():
        return made.json()["id"]
    listed = ok(requests.get(f"{t.url}{collection}", params={"compartmentId": compartment}, auth=t.admin))
    return (listed.get("items") if isinstance(listed, dict) else listed)[-1]["id"]


@pytest.mark.parametrize("name,collection,body", TABLE, ids=[row[0] for row in TABLE])
def test_compartment_grant(world, name, collection, body):
    t, where = world
    def filled(value, refs):
        if isinstance(value, list):
            return [filled(v, refs) for v in value]
        if not isinstance(value, str):
            return value
        for ref, to in refs.items():
            value = value.replace(ref, to)
        return value

    ids = {}
    for key, compartment in where.items():
        refs = {"$name": f"{name}-{key}"}
        if any("$subnet" in str(v) or "$vcn" in str(v) for v in body.values()):
            refs["$vcn"] = create(t, "/20160918/vcns", {"cidrBlock": "10.2.0.0/16"}, compartment)
            refs["$subnet"] = create(t, "/20160918/subnets",
                                     {"vcnId": refs["$vcn"], "cidrBlock": "10.2.1.0/24"}, compartment)
        ids[key] = create(t, collection, {k: filled(v, refs) for k, v in body.items()}, compartment)
    _, in_app = t.principal(f"app-{name}", "Allow group {group} to manage all-resources in compartment app")
    _, in_child = t.principal(f"child-{name}", "Allow group {group} to manage all-resources in compartment app:child")
    _, anywhere = t.principal(f"any-{name}", "Allow group {group} to manage all-resources in tenancy")
    enforce(t.url)
    try:
        def get(who, key, **params):
            return requests.get(f"{t.url}{collection}/{ids[key]}", auth=who, params=params).status_code

        assert get(in_app, "app") == 200, "denied in the granted compartment"
        assert get(in_app, "child") == 200, "not inherited by the child"
        assert get(in_app, "other") == 404, "allowed in a sibling compartment"
        assert get(in_child, "child") == 200
        assert get(in_child, "app") == 404, "a child's grant reached the parent"
        # The request cannot choose the compartment a resource is judged in.
        assert get(in_app, "other", compartmentId=where["app"]) == 404
        assert get(anywhere, "other") == 200
    finally:
        enforce(t.url, "audit")


def test_names_are_placed_like_ids(world):
    t, where = world
    zones = {k: f"named-{k}.example.com" for k in ("app", "other")}
    for k, name in zones.items():
        create(t, "/20180115/zones", {"name": name, "zoneType": "PRIMARY"}, where[k])
    _, in_app = t.principal("by-name", "Allow group {group} to manage all-resources in compartment app")
    enforce(t.url)
    try:
        get = lambda k, **p: requests.get(f"{t.url}/20180115/zones/{zones[k]}", auth=in_app, params=p).status_code
        assert get("app") == 200
        assert get("other") == 404 and get("other", compartmentId=where["app"]) == 404
    finally:
        enforce(t.url, "audit")


def test_objects_follow_their_bucket(world):
    t, where = world
    os_ = oci.object_storage.ObjectStorageClient(t.cfg, signer=t.admin, service_endpoint=t.url)
    ns = os_.get_namespace().data
    for key in ("app", "other"):
        os_.create_bucket(ns, oci.object_storage.models.CreateBucketDetails(name=f"b-{key}", compartment_id=where[key]))
        for obj in ("a.txt", "dir/b.txt"):
            os_.put_object(ns, f"b-{key}", obj, io.BytesIO(b"x"))
    cfg, app = t.principal("app-objects", "Allow group {group} to manage object-family in compartment app")
    _, one = t.principal("one-object", "Allow group {group} to manage object-family in tenancy "
                         "where all {{target.bucket.name = 'b-app', target.object.name = 'dir/*'}}")
    _, pattern = t.principal("one-object-p", "Allow group {group} to manage object-family in tenancy "
                             "where target.object.name = /dir*/")

    def client(who):
        return oci.object_storage.ObjectStorageClient(cfg, signer=who, service_endpoint=t.url)

    def reads(who, bucket, obj):
        try:
            client(who).get_object(ns, bucket, obj)
        except oci.exceptions.ServiceError as e:
            assert e.status == 404
            return False
        return True

    enforce(t.url)
    try:
        assert reads(app, "b-app", "a.txt") and reads(app, "b-app", "dir/b.txt")
        assert not reads(app, "b-other", "a.txt")
        client(app).put_object(ns, "b-app", "c.txt", io.BytesIO(b"x"))
        with pytest.raises(oci.exceptions.ServiceError):
            client(app).put_object(ns, "b-other", "c.txt", io.BytesIO(b"x"))
        assert reads(pattern, "b-app", "dir/b.txt") and not reads(pattern, "b-app", "a.txt")
        assert not reads(one, "b-app", "a.txt")
    finally:
        enforce(t.url, "audit")


def test_target_ids_name_one_resource(world):
    t, where = world
    admin = oci.streaming.StreamAdminClient(t.cfg, signer=t.admin, service_endpoint=t.url)
    model = oci.streaming.models.CreateStreamDetails
    a, b = (admin.create_stream(model(name=n, partitions=1, compartment_id=where["app"])).data.id for n in ("ta", "tb"))
    _, only = t.principal("only-a", "Allow group {group} to manage all-resources in compartment app "
                          f"where target.stream.id = '{a}'")
    _, not_a = t.principal("not-a", "Allow group {group} to manage all-resources in compartment app "
                           f"where target.stream.id != '{a}'")
    _, unknown = t.principal("unknown", "Allow group {group} to manage all-resources in compartment app "
                             "where target.nonsense.thing != 'x'")

    def reads(who, stream):
        try:
            oci.streaming.StreamAdminClient(t.cfg, signer=who, service_endpoint=t.url).get_stream(stream)
        except oci.exceptions.ServiceError:
            return False
        return True

    enforce(t.url)
    try:
        assert reads(only, a) and not reads(only, b)
        assert reads(not_a, b) and not reads(not_a, a)
        assert not reads(unknown, a)
    finally:
        enforce(t.url, "audit")


def test_location_names_are_read_from_the_policy_compartment(world):
    t, where = world
    twin = t.compartment(where["other"], "child")
    ids = [create(t, "/20160918/vcns", {"cidrBlock": "10.1.0.0/16"}, c) for c in (where["child"], twin)]
    _, in_app = t.principal("twin", "Allow group {group} to manage all-resources in compartment child",
                            attached=where["app"])
    enforce(t.url)
    try:
        codes = [requests.get(f"{t.url}/20160918/vcns/{i}", auth=in_app).status_code for i in ids]
        assert codes == [200, 404]
    finally:
        enforce(t.url, "audit")


def test_a_bucket_is_the_one_in_the_namespace_asked(world):
    """Two namespaces may each hold a bucket of one name, in different compartments."""
    t, where = world
    for namespace, compartment in [("first", where["app"]), ("second", where["other"])]:
        ok(requests.post(f"{t.url}/n/{namespace}/b/", auth=t.admin,
                         json={"name": "twin", "compartmentId": compartment}))
    _, in_app = t.principal("twin-app", "Allow group {group} to manage all-resources in compartment app")
    _, in_other = t.principal("twin-other", "Allow group {group} to manage all-resources in compartment other")
    enforce(t.url)
    try:
        get = lambda who, namespace: requests.get(f"{t.url}/n/{namespace}/b/twin", auth=who).status_code
        assert get(in_app, "first") == 200 and get(in_other, "second") == 200
        assert get(in_app, "second") == 404 and get(in_other, "first") == 404
    finally:
        enforce(t.url, "audit")


def test_email_is_submitted_in_a_compartment(world):
    t, where = world
    for key in ("app", "other"):
        create(t, "/20170907/senders", {"emailAddress": f"from-{key}@submit.example"}, where[key])
    _, in_app = t.principal("mail-app", "Allow group {group} to manage email-family in compartment app")

    def submit(key, compartment):
        return requests.post(f"{t.url}/20220926/actions/submitEmail", auth=in_app, json={
            "sender": {"senderAddress": {"email": f"from-{key}@submit.example"}, "compartmentId": where[compartment]},
            "recipients": {"to": [{"email": "a@rcpt.example"}]}, "subject": "s", "bodyText": "b"}).status_code

    enforce(t.url)
    try:
        assert submit("app", "app") == 200, "denied in the granted compartment"
        assert submit("other", "other") != 200, "allowed in a sibling compartment"
        assert submit("other", "app") != 200, "the request chose the compartment its sender is judged in"
    finally:
        enforce(t.url, "audit")
