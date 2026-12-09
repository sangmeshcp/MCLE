# verifies(L2): oci/objectstorage: PutObjectLifecyclePolicy, GetObjectLifecyclePolicy, DeleteObjectLifecyclePolicy
# verifies(L2): oci/events: CreateRule, GetRule, ListRules, UpdateRule, DeleteRule
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

import oci
import pytest
import requests
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from conftest import start

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
COMP = "ocid1.compartment.oc1..c"
M = oci.object_storage.models


def clients(url, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    kw = {"signer": signer, "service_endpoint": url}
    return (oci.object_storage.ObjectStorageClient(cfg, **kw), oci.events.EventsClient(cfg, **kw),
            oci.ons.NotificationControlPlaneClient(cfg, **kw), oci.ons.NotificationDataPlaneClient(cfg, **kw))


@pytest.fixture
def hook():
    seen = []

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *a):
            pass

    srv = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{srv.server_port}/events", seen
    srv.shutdown()


def test_object_events_reach_rule_topics(mcle, tmp_path, hook):
    url, seen = hook
    os_, events, cp, dp = clients(mcle, tmp_path)
    ns = os_.get_namespace().data
    topic = cp.create_topic(oci.ons.models.CreateTopicDetails(name="obj-events", compartment_id=COMP)).data.topic_id
    dp.create_subscription(oci.ons.models.CreateSubscriptionDetails(
        topic_id=topic, compartment_id=COMP, protocol="CUSTOM_HTTPS", endpoint=url))
    cond = {"eventType": ["com.oraclecloud.objectstorage.createobject",
                          "com.oraclecloud.objectstorage.deleteobject"],
            "data": {"additionalDetails": {"bucketName": "evt-*"}}}
    rule = events.create_rule(oci.events.models.CreateRuleDetails(
        display_name="objects", compartment_id=COMP, is_enabled=True, condition=json.dumps(cond),
        actions=oci.events.models.ActionDetailsList(actions=[
            oci.events.models.CreateNotificationServiceActionDetails(action_type="ONS", is_enabled=True,
                                                                     topic_id=topic)]))).data
    assert events.get_rule(rule.id).data.display_name == "objects"
    assert any(r.id == rule.id for r in events.list_rules(COMP).data)

    os_.create_bucket(ns, M.CreateBucketDetails(name="evt-on", compartment_id=COMP, object_events_enabled=True))
    os_.create_bucket(ns, M.CreateBucketDetails(name="evt-off", compartment_id=COMP))
    os_.put_object(ns, "evt-on", "a.txt", b"hello")
    os_.put_object(ns, "evt-on", "a.txt", b"again")  # an update: not in the rule
    os_.put_object(ns, "evt-off", "b.txt", b"x")
    os_.delete_object(ns, "evt-on", "a.txt")

    end = time.time() + 5
    while len(seen) < 2 and time.time() < end:
        time.sleep(0.05)
    time.sleep(0.2)
    seen.sort(key=lambda e: e["eventType"])
    assert [e["eventType"] for e in seen] == ["com.oraclecloud.objectstorage.createobject",
                                              "com.oraclecloud.objectstorage.deleteobject"]
    created = seen[0]
    assert created["source"] == "ObjectStorage" and created["eventTypeVersion"] == "2.0"
    assert created["data"]["resourceName"] == "a.txt"
    assert created["data"]["resourceId"] == f"/n/{ns}/b/evt-on/o/a.txt"
    assert created["data"]["compartmentId"] == COMP
    details = created["data"]["additionalDetails"]
    assert details["bucketName"] == "evt-on" and details["namespace"] == ns
    assert details["bucketId"].startswith("ocid1.bucket.")

    events.update_rule(rule.id, oci.events.models.UpdateRuleDetails(is_enabled=False))
    os_.put_object(ns, "evt-on", "after-disable.txt", b"muted")
    time.sleep(0.3)
    assert len(seen) == 2
    events.delete_rule(rule.id)


@pytest.fixture(scope="module")
def fixed():
    yield from start({"MCLE_CLOCK": "fixed:2026-01-01T10:00:00Z"})


def test_lifecycle_policy(fixed, tmp_path):
    os_ = clients(fixed, tmp_path)[0]
    ns = os_.get_namespace().data
    os_.create_bucket(ns, M.CreateBucketDetails(name="aging", compartment_id=COMP, versioning="Enabled"))
    with pytest.raises(oci.exceptions.ServiceError) as e:
        os_.get_object_lifecycle_policy(ns, "aging")
    assert e.value.status == 404

    R = M.ObjectLifecycleRule
    os_.put_object_lifecycle_policy(ns, "aging", M.PutObjectLifecyclePolicyDetails(items=[
        R(name="tmp", action="DELETE", time_amount=1, time_unit="DAYS", is_enabled=True,
          object_name_filter=M.ObjectNameFilter(inclusion_prefixes=["tmp/"], exclusion_patterns=["*.keep"])),
        R(name="old", action="DELETE", time_amount=2, time_unit="DAYS", is_enabled=True,
          target="previous-object-versions"),
        R(name="uploads", action="ABORT", time_amount=1, time_unit="DAYS", is_enabled=True,
          target="multipart-uploads"),
        R(name="cold", action="ARCHIVE", time_amount=1, time_unit="DAYS", is_enabled=True),
    ]))
    got = os_.get_object_lifecycle_policy(ns, "aging").data
    assert [r.name for r in got.items] == ["tmp", "old", "uploads", "cold"]
    assert got.items[0].target == "objects" and got.time_created

    os_.put_object(ns, "aging", "tmp/a", b"1")
    os_.put_object(ns, "aging", "tmp/b.keep", b"1")
    os_.put_object(ns, "aging", "data/v", b"1")
    os_.put_object(ns, "aging", "data/v", b"2")
    os_.create_multipart_upload(ns, "aging", M.CreateMultipartUploadDetails(object="big"))

    names = lambda: sorted(o.name for o in os_.list_objects(ns, "aging").data.objects)
    versions = lambda: sorted(o.name for o in os_.list_object_versions(ns, "aging").data.items
                              if not o.is_delete_marker)
    requests.post(f"{fixed}/_mcle/clock/advance", json={"ms": 23 * 3600 * 1000})
    assert names() == ["data/v", "tmp/a", "tmp/b.keep"]
    requests.post(f"{fixed}/_mcle/clock/advance", json={"ms": 3600 * 1000})
    assert names() == ["data/v", "tmp/b.keep"]
    assert os_.list_multipart_uploads(ns, "aging").data == []
    # tmp/a and the first data/v are previous versions; they go two days after being replaced.
    assert versions() == ["data/v", "data/v", "tmp/a", "tmp/b.keep"]
    requests.post(f"{fixed}/_mcle/clock/advance", json={"ms": 24 * 3600 * 1000})
    assert versions() == ["data/v", "tmp/a", "tmp/b.keep"]
    requests.post(f"{fixed}/_mcle/clock/advance", json={"ms": 24 * 3600 * 1000})
    assert versions() == ["data/v", "tmp/b.keep"]

    os_.delete_object_lifecycle_policy(ns, "aging")
    with pytest.raises(oci.exceptions.ServiceError):
        os_.get_object_lifecycle_policy(ns, "aging")
