# verifies(L2): oci/ons: CreateTopic, GetTopic, ListTopics, UpdateTopic, DeleteTopic
# verifies(L2): oci/ons: CreateSubscription, GetSubscription, ListSubscriptions, UpdateSubscription, DeleteSubscription
import json
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.ons.models


@pytest.fixture
def clients(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    kw = {"signer": signer, "service_endpoint": mcle}
    return oci.ons.NotificationControlPlaneClient(cfg, **kw), oci.ons.NotificationDataPlaneClient(cfg, **kw)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def test_topics(clients, comp):
    cp, _ = clients
    t = cp.create_topic(M.CreateTopicDetails(name="alerts", compartment_id=comp, description="d")).data
    assert t.topic_id.startswith("ocid1.onstopic.") and t.lifecycle_state == "ACTIVE" and t.name == "alerts"
    with pytest.raises(oci.exceptions.ServiceError) as e:
        cp.create_topic(M.CreateTopicDetails(name="alerts", compartment_id=comp))
    assert e.value.status == 409

    cp.create_topic(M.CreateTopicDetails(name="other", compartment_id=comp))
    assert cp.get_topic(t.topic_id).data.description == "d"
    assert sorted(x.name for x in cp.list_topics(comp).data) == ["alerts", "other"]

    cp.update_topic(t.topic_id, M.TopicAttributesDetails(description="changed"))
    assert cp.get_topic(t.topic_id).data.description == "changed"

    cp.delete_topic(t.topic_id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        cp.get_topic(t.topic_id)
    assert e.value.status == 404
    assert [x.name for x in cp.list_topics(comp).data] == ["other"]


def test_subscriptions(clients, comp):
    cp, dp = clients
    topic = cp.create_topic(M.CreateTopicDetails(name="t", compartment_id=comp)).data.topic_id
    other = cp.create_topic(M.CreateTopicDetails(name="u", compartment_id=comp)).data.topic_id
    s = dp.create_subscription(M.CreateSubscriptionDetails(
        topic_id=topic, compartment_id=comp, protocol="EMAIL", endpoint="ops@example.com")).data
    dp.create_subscription(M.CreateSubscriptionDetails(
        topic_id=other, compartment_id=comp, protocol="EMAIL", endpoint="x@example.com"))
    assert s.id.startswith("ocid1.onssubscription.") and s.protocol == "EMAIL" and s.topic_id == topic

    assert dp.get_subscription(s.id).data.endpoint == "ops@example.com"
    assert [x.id for x in dp.list_subscriptions(comp, topic_id=topic).data] == [s.id]
    assert len(dp.list_subscriptions(comp).data) == 2

    dp.update_subscription(s.id, M.UpdateSubscriptionDetails(delivery_policy=M.DeliveryPolicy(
        backoff_retry_policy=M.BackoffRetryPolicy(max_retry_duration=60000, policy_type="EXPONENTIAL"))))
    assert json.loads(dp.get_subscription(s.id).data.deliver_policy)["backoffRetryPolicy"]["maxRetryDuration"] == 60000

    dp.delete_subscription(s.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        dp.get_subscription(s.id)
    assert e.value.status == 404
    assert len(dp.list_subscriptions(comp).data) == 1
