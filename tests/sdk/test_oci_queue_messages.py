# verifies(L2): oci/queue: CreateQueue, GetQueue, ListQueues, UpdateQueue, DeleteQueue, PurgeQueue
# verifies(L2): oci/queue: ChangeQueueCompartment, GetWorkRequest, ListWorkRequests, ListWorkRequestErrors, ListWorkRequestLogs
# verifies(L2): oci/queue: PutMessages, GetMessages, DeleteMessage, UpdateMessage, DeleteMessages, UpdateMessages, GetStats
import time

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
COMP = "ocid1.compartment.oc1..c"
M = oci.queue.models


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
    return oci.queue.QueueAdminClient(cfg, **kw), oci.queue.QueueClient(cfg, **kw)


def make(admin, name, **kw):
    r = admin.create_queue(M.CreateQueueDetails(display_name=name, compartment_id=COMP, **kw))
    wr = r.headers["opc-work-request-id"]
    qid = admin.get_work_request(wr).data.resources[0].identifier
    return admin.get_queue(qid).data


def get(q, qid, limit=10, **kw):
    return q.get_messages(qid, limit=limit, timeout_in_seconds=0, **kw).data.messages


def test_messages_visibility_and_batches(clients):
    admin, q = clients
    queue = make(admin, "work", visibility_in_seconds=1)
    assert queue.lifecycle_state == "ACTIVE" and queue.messages_endpoint and queue.retention_in_seconds == 86400
    assert [x.id for x in admin.list_queues(compartment_id=COMP, display_name="work").data.items] == [queue.id]

    put = q.put_messages(queue.id, M.PutMessagesDetails(messages=[
        M.PutMessagesDetailsEntry(content="a", metadata=M.MessageMetadata(channel_id="ch1",
                                                                          custom_properties={"k": "v"})),
        M.PutMessagesDetailsEntry(content="b"),
        M.PutMessagesDetailsEntry(content="c")])).data.messages
    assert len({m.id for m in put}) == 3 and all(isinstance(m.id, int) for m in put)
    stats = q.get_stats(queue.id).data
    assert stats.queue.visible_messages == 3 and stats.queue.size_in_bytes == 3

    got = get(q, queue.id)
    assert [m.content for m in got] == ["a", "b", "c"]
    assert got[0].metadata.channel_id == "ch1" and got[0].metadata.custom_properties == {"k": "v"}
    assert got[0].delivery_count == 1 and got[0].id == put[0].id
    assert get(q, queue.id) == []
    assert q.get_stats(queue.id).data.queue.in_flight_messages == 3

    q.delete_message(queue.id, got[0].receipt)
    res = q.delete_messages(queue.id, M.DeleteMessagesDetails(entries=[
        M.DeleteMessagesDetailsEntry(receipt=got[1].receipt), M.DeleteMessagesDetailsEntry(receipt="nope")])).data
    assert res.client_failures == 1 and res.entries[1].error_code
    upd = q.update_message(queue.id, got[2].receipt, M.UpdateMessageDetails(visibility_in_seconds=0)).data
    assert upd.id == put[2].id
    (again,) = get(q, queue.id)
    assert again.content == "c" and again.delivery_count == 2
    res = q.update_messages(queue.id, M.UpdateMessagesDetails(entries=[
        M.UpdateMessagesDetailsEntry(receipt=again.receipt, visibility_in_seconds=0)])).data
    assert res.client_failures == 0 and res.entries[0].id == put[2].id
    time.sleep(0.05)
    assert [m.content for m in get(q, queue.id, visibility_in_seconds=5)] == ["c"]

    with pytest.raises(oci.exceptions.ServiceError) as e:
        q.delete_message(queue.id, "nope")
    assert e.value.status == 404


def test_dead_letters_purge_and_delete(clients):
    admin, q = clients
    queue = make(admin, "dlq", dead_letter_queue_delivery_count=2, visibility_in_seconds=1)
    q.put_messages(queue.id, M.PutMessagesDetails(messages=[M.PutMessagesDetailsEntry(content="x")]))
    for _ in range(2):
        (m,) = get(q, queue.id)
        q.update_message(queue.id, m.receipt, M.UpdateMessageDetails(visibility_in_seconds=0))
    assert get(q, queue.id) == []
    assert q.get_stats(queue.id).data.dlq.visible_messages == 1

    admin.update_queue(queue.id, M.UpdateQueueDetails(visibility_in_seconds=60))
    assert admin.get_queue(queue.id).data.visibility_in_seconds == 60
    q.put_messages(queue.id, M.PutMessagesDetails(messages=[M.PutMessagesDetailsEntry(content="y")]))
    admin.purge_queue(queue.id, M.PurgeQueueDetails(purge_type="BOTH"))
    s = q.get_stats(queue.id).data
    assert s.queue.visible_messages == 0 and s.dlq.visible_messages == 0

    admin.delete_queue(queue.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        q.get_messages(queue.id, timeout_in_seconds=0)
    assert e.value.status == 404


def test_compartment_and_work_requests(clients):
    admin, _ = clients
    r = admin.create_queue(M.CreateQueueDetails(display_name="wr", compartment_id=COMP))
    wr = r.headers["opc-work-request-id"]
    assert admin.get_work_request(wr).data.id == wr
    assert admin.list_work_request_errors(wr).data.items == []
    assert admin.list_work_request_logs(wr).data.items == []
    assert wr in [w.id for w in admin.list_work_requests(compartment_id=COMP).data.items]
    qid = admin.get_work_request(wr).data.resources[0].identifier
    other = "ocid1.compartment.oc1..other"
    admin.change_queue_compartment(qid, M.ChangeQueueCompartmentDetails(compartment_id=other))
    assert admin.get_queue(qid).data.compartment_id == other
    admin.delete_queue(qid)
