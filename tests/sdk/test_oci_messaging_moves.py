# verifies(L2): oci/queue: CreateConsumerGroup, GetConsumerGroup, ListConsumerGroups, UpdateConsumerGroup, DeleteConsumerGroup, ListChannels
# verifies(L2): oci/streaming: ListWorkRequestErrors
# verifies(L2): oci/streaming: CreateConnectHarness, GetConnectHarness, ListConnectHarnesses, UpdateConnectHarness, DeleteConnectHarness, ChangeConnectHarnessCompartment
# verifies(L2): oci/streaming: ChangeStreamCompartment, ChangeStreamPoolCompartment
# verifies(L2): oci/ons: ChangeTopicCompartment, ChangeSubscriptionCompartment, ResendSubscriptionConfirmation, GetConfirmSubscription, GetUnsubscription
# verifies(L2): oci/vault: RotateSecret, CancelSecretRotation, ChangeSecretCompartment
# verifies(L2): oci/kms: ChangeVaultCompartment, ChangeKeyCompartment, GetVaultUsage
import base64
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlparse

import oci
import pytest
import requests

from test_oci_iam_compartments import Tenant

COMP = "ocid1.compartment.oc1..c"
OTHER = "ocid1.compartment.oc1..d"


@pytest.fixture
def tenant(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    return lambda cls, **kw: cls(t.cfg, signer=t.admin, service_endpoint=mcle, **kw)


def name():
    return "n" + uuid.uuid4().hex[:8]


def status(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status


def test_consumer_groups(tenant):
    M = oci.queue.models
    admin, q = tenant(oci.queue.QueueAdminClient), tenant(oci.queue.QueueClient)
    r = admin.create_queue(M.CreateQueueDetails(display_name=name(), compartment_id=COMP))
    qid = admin.get_work_request(r.headers["opc-work-request-id"]).data.resources[0].identifier
    put = lambda text, ch: q.put_messages(qid, M.PutMessagesDetails(messages=[
        M.PutMessagesDetailsEntry(content=text, metadata=M.MessageMetadata(channel_id=ch))]))
    put("before", "a")
    r = admin.create_consumer_group(M.CreateConsumerGroupDetails(display_name="audit", queue_id=qid))
    gid = admin.get_work_request(r.headers["opc-work-request-id"]).data.resources[0].identifier
    assert admin.get_consumer_group(gid).data.queue_id == qid
    assert [g.id for g in admin.list_consumer_groups(queue_id=qid).data.items] == [gid]
    put("after", "b")

    def read(**kw):
        return q.get_messages(qid, limit=10, timeout_in_seconds=0, **kw).data.messages

    assert q.list_channels(qid).data.items == ["a", "b"]
    (copy,) = read(consumer_group_id=gid)
    assert copy.content == "after"
    q.delete_message(qid, copy.receipt, consumer_group_id=gid)
    # The queue's own consumers are not affected by the group.
    assert [m.content for m in read()] == ["before", "after"]

    admin.update_consumer_group(gid, M.UpdateConsumerGroupDetails(is_enabled=False))
    put("while disabled", "a")
    assert read(consumer_group_id=gid) == []
    assert status(admin.create_consumer_group, M.CreateConsumerGroupDetails(
        display_name="f", queue_id=qid, filter="x")) == 400
    admin.delete_consumer_group(gid)
    assert status(admin.get_consumer_group, gid) == 404
    assert status(read, consumer_group_id=gid) == 404


def test_connect_harness_and_stream_moves(tenant):
    M = oci.streaming.models
    admin = tenant(oci.streaming.StreamAdminClient)
    made = admin.create_connect_harness(M.CreateConnectHarnessDetails(name=name(), compartment_id=COMP))
    h = made.data
    assert h.lifecycle_state == "ACTIVE"
    if hasattr(admin, "list_work_request_errors"):
        assert admin.list_work_request_errors(made.headers["opc-work-request-id"]).data.items == []
    assert [x.id for x in admin.list_connect_harnesses(COMP, name=h.name).data] == [h.id]
    admin.update_connect_harness(h.id, M.UpdateConnectHarnessDetails(freeform_tags={"a": "b"}))
    admin.change_connect_harness_compartment(h.id, M.ChangeConnectHarnessCompartmentDetails(compartment_id=OTHER))
    moved = admin.get_connect_harness(h.id).data
    assert moved.compartment_id == OTHER and moved.freeform_tags == {"a": "b"}
    admin.delete_connect_harness(h.id)
    assert status(admin.get_connect_harness, h.id) == 404

    pool = admin.create_stream_pool(M.CreateStreamPoolDetails(name=name(), compartment_id=COMP)).data
    stream = admin.create_stream(M.CreateStreamDetails(name=name(), partitions=1, stream_pool_id=pool.id)).data
    admin.change_stream_compartment(stream.id, M.ChangeStreamCompartmentDetails(compartment_id=OTHER))
    admin.change_stream_pool_compartment(pool.id, M.ChangeStreamPoolCompartmentDetails(compartment_id=OTHER))
    assert admin.get_stream(stream.id).data.compartment_id == OTHER
    assert admin.get_stream_pool(pool.id).data.compartment_id == OTHER


class Receiver(BaseHTTPRequestHandler):
    urls = []

    def do_POST(self):
        self.rfile.read(int(self.headers.get("content-length", 0)))
        self.urls.append(self.headers.get("x-oci-ns-confirmationurl"))
        self.send_response(200)
        self.end_headers()

    def log_message(self, *a):
        pass


def test_subscription_confirmation_and_moves(tenant):
    M = oci.ons.models
    cp = tenant(oci.ons.NotificationControlPlaneClient)
    dp = tenant(oci.ons.NotificationDataPlaneClient)
    server = HTTPServer(("127.0.0.1", 0), Receiver)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        topic = cp.create_topic(M.CreateTopicDetails(name=name(), compartment_id=COMP)).data
        sub = dp.create_subscription(M.CreateSubscriptionDetails(
            topic_id=topic.topic_id, compartment_id=COMP, protocol="HTTPS",
            endpoint=f"http://127.0.0.1:{server.server_port}/hook")).data
        Receiver.urls.clear()
        dp.resend_subscription_confirmation(sub.id)
        for _ in range(100):
            if Receiver.urls:
                break
            time.sleep(0.05)
        url = Receiver.urls[0]
        token = urlparse(url).query.split("&")[0].split("=")[1]
        assert requests.get(url.replace(token, token + "x")).status_code == 404
        done = requests.get(url).json()
        assert done["topicId"] == topic.topic_id and done["subscriptionId"] == sub.id
        assert dp.get_confirm_subscription(sub.id, token, "HTTPS").data.topic_name == topic.name
        cp.change_topic_compartment(topic.topic_id, M.ChangeCompartmentDetails(compartment_id=OTHER))
        dp.change_subscription_compartment(sub.id, M.ChangeCompartmentDetails(compartment_id=OTHER))
        assert cp.get_topic(topic.topic_id).data.compartment_id == OTHER
        assert dp.get_subscription(sub.id).data.compartment_id == OTHER
        assert requests.get(done["unsubscribeUrl"]).status_code == 200
        assert status(dp.get_subscription, sub.id) == 404
    finally:
        server.shutdown()


def test_secret_rotation_and_moves(tenant):
    K = oci.key_management.models
    V = oci.vault.models
    kv = tenant(oci.key_management.KmsVaultClient)
    vault = kv.create_vault(K.CreateVaultDetails(compartment_id=COMP, display_name="v", vault_type="DEFAULT")).data
    km = tenant(oci.key_management.KmsManagementClient)
    km.base_client.session.headers["Host"] = urlparse(vault.management_endpoint).netloc
    key = km.create_key(K.CreateKeyDetails(compartment_id=COMP, display_name="k",
                                           key_shape=K.KeyShape(algorithm="AES", length=32))).data
    usage = kv.get_vault_usage(vault.id).data
    assert (usage.key_count, usage.key_version_count, usage.software_key_count) == (1, 1, 0)

    vaults, secrets = tenant(oci.vault.VaultsClient), tenant(oci.secrets.SecretsClient)

    def value(sid):
        return base64.b64decode(secrets.get_secret_bundle(sid).data.secret_bundle_content.content).decode()

    s = vaults.create_secret(V.CreateSecretDetails(
        compartment_id=COMP, vault_id=vault.id, key_id=key.id, secret_name=name(), enable_auto_generation=True,
        secret_generation_context=V.PassphraseGenerationContext(
            generation_template="SECRETS_DEFAULT_PASSWORD", passphrase_length=20,
            secret_template='{"password":"%GENERATED_SECRET%"}'))).data
    first = value(s.id)
    assert first.startswith('{"password":"') and len(first) == 20 + len('{"password":""}')
    vaults.rotate_secret(s.id)
    assert value(s.id) != first
    after = vaults.get_secret(s.id).data
    assert after.current_version_number == 2 and after.last_rotation_time
    assert status(vaults.cancel_secret_rotation, s.id) == 409

    plain = vaults.create_secret(V.CreateSecretDetails(
        compartment_id=COMP, vault_id=vault.id, key_id=key.id, secret_name=name(),
        secret_content=V.Base64SecretContentDetails(content=base64.b64encode(b"x").decode()))).data
    assert status(vaults.rotate_secret, plain.id) == 400

    vaults.change_secret_compartment(s.id, V.ChangeSecretCompartmentDetails(compartment_id=OTHER))
    kv.change_vault_compartment(vault.id, K.ChangeVaultCompartmentDetails(compartment_id=OTHER))
    km.change_key_compartment(key.id, K.ChangeKeyCompartmentDetails(compartment_id=OTHER))
    assert vaults.get_secret(s.id).data.compartment_id == OTHER
    assert kv.get_vault(vault.id).data.compartment_id == OTHER
    assert km.get_key(key.id).data.compartment_id == OTHER
