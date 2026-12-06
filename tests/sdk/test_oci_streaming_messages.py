# verifies(L2): oci/streaming: PutMessages, GetMessages, CreateCursor, CreateGroupCursor, GetGroup, UpdateGroup, ConsumerCommit, ConsumerHeartbeat
import base64
from datetime import datetime, timedelta, timezone

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
COMP = "ocid1.compartment.oc1..c"
M = oci.streaming.models


@pytest.fixture
def clients(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    admin = oci.streaming.StreamAdminClient(cfg, signer=signer, service_endpoint=mcle)
    return admin, oci.streaming.StreamClient(cfg, signer=signer, service_endpoint=mcle)


def b64(s):
    return base64.b64encode(s.encode()).decode()


def text(m):
    return base64.b64decode(m.value).decode()


def test_put_cursors_and_groups(clients):
    admin, sc = clients
    s = admin.create_stream(M.CreateStreamDetails(name="events", partitions=2, compartment_id=COMP)).data
    assert s.messages_endpoint.startswith("https://cell-1.streaming.")

    put = sc.put_messages(s.id, M.PutMessagesDetails(messages=[
        M.PutMessagesDetailsEntry(key=b64("a"), value=b64(f"m{i}")) for i in range(3)] + [
        M.PutMessagesDetailsEntry(value=b64("nokey"))])).data
    assert put.failures == 0 and len(put.entries) == 4
    keyed = {e.partition for e in put.entries[:3]}
    assert len(keyed) == 1 and [e.offset for e in put.entries[:3]] == [0, 1, 2]
    p = keyed.pop()

    c = sc.create_cursor(s.id, M.CreateCursorDetails(partition=p, type="TRIM_HORIZON")).data.value
    r = sc.get_messages(s.id, c, limit=2)
    assert [text(m) for m in r.data] == ["m0", "m1"] and base64.b64decode(r.data[0].key) == b"a"
    r2 = sc.get_messages(s.id, r.headers["opc-next-cursor"])
    assert [text(m) for m in r2.data] == ["m2"]
    after = sc.create_cursor(s.id, M.CreateCursorDetails(partition=p, type="AFTER_OFFSET", offset=0)).data.value
    assert [m.offset for m in sc.get_messages(s.id, after).data] == [1, 2]
    latest = sc.create_cursor(s.id, M.CreateCursorDetails(partition=p, type="LATEST")).data.value
    assert sc.get_messages(s.id, latest).data == []
    future = (datetime.now(timezone.utc) + timedelta(hours=1)).isoformat()
    at = sc.create_cursor(s.id, M.CreateCursorDetails(partition=p, type="AT_TIME", time=future)).data.value
    assert sc.get_messages(s.id, at).data == []

    g = sc.create_group_cursor(s.id, M.CreateGroupCursorDetails(
        type="TRIM_HORIZON", group_name="workers", instance_name="w1", commit_on_get=True)).data.value
    first = sc.get_messages(s.id, g, limit=10)
    assert sorted(text(m) for m in first.data) == ["m0", "m1", "m2", "nokey"]
    assert sc.get_messages(s.id, first.headers["opc-next-cursor"]).data == []
    group = sc.get_group(s.id, "workers").data
    assert sorted(r.committed_offset for r in group.reservations) in ([0, 4], [1, 3], [3, 1]) and {r.reserved_instance for r in group.reservations} == {"w1"}

    sc.update_group(s.id, "workers", M.UpdateGroupDetails(type="TRIM_HORIZON"))
    manual = sc.create_group_cursor(s.id, M.CreateGroupCursorDetails(
        type="TRIM_HORIZON", group_name="workers", commit_on_get=False)).data.value
    got = sc.get_messages(s.id, manual, limit=10)
    assert len(got.data) == 4
    nxt = got.headers["opc-next-cursor"]
    assert len(sc.get_messages(s.id, manual).data) == 4
    sc.consumer_heartbeat(s.id, nxt)
    sc.consumer_commit(s.id, nxt)
    assert sc.get_messages(s.id, manual).data == []

    with pytest.raises(oci.exceptions.ServiceError) as e:
        sc.get_messages(s.id, "not-a-cursor")
    assert e.value.status == 400
    admin.delete_stream(s.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        sc.put_messages(s.id, M.PutMessagesDetails(messages=[M.PutMessagesDetailsEntry(value=b64("x"))]))
    assert e.value.status == 404
