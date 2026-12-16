# verifies(L2): oci/streaming: CreateStream, GetStream, ListStreams, UpdateStream, DeleteStream, GetWorkRequest
# verifies(L2): oci/streaming: CreateStreamPool, GetStreamPool, ListStreamPools, UpdateStreamPool, DeleteStreamPool
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.streaming.models


@pytest.fixture
def admin(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return oci.streaming.StreamAdminClient(cfg, signer=signer, service_endpoint=mcle)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def test_streams(admin, comp):
    r = admin.create_stream(M.CreateStreamDetails(name="events", partitions=2, compartment_id=comp,
                                                  retention_in_hours=48))
    s = r.data
    assert s.id.startswith("ocid1.stream.") and s.partitions == 2 and s.retention_in_hours == 48
    assert s.lifecycle_state in ("ACTIVE", "CREATING")
    assert r.headers["opc-work-request-id"]

    admin.create_stream(M.CreateStreamDetails(name="other", partitions=1, compartment_id=comp))
    assert admin.get_stream(s.id).data.name == "events"
    assert sorted(x.name for x in admin.list_streams(compartment_id=comp).data) == ["events", "other"]
    assert [x.name for x in admin.list_streams(compartment_id=comp, name="other").data] == ["other"]

    admin.update_stream(s.id, M.UpdateStreamDetails(freeform_tags={"env": "test"}))
    assert admin.get_stream(s.id).data.freeform_tags == {"env": "test"}

    admin.delete_stream(s.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        admin.get_stream(s.id)
    assert e.value.status == 404
    assert "events" not in [x.name for x in admin.list_streams(compartment_id=comp).data]


def test_stream_pools(admin, comp):
    p = admin.create_stream_pool(M.CreateStreamPoolDetails(name="pool", compartment_id=comp)).data
    assert p.id.startswith("ocid1.streampool.") and p.name == "pool"
    admin.create_stream_pool(M.CreateStreamPoolDetails(name="pool2", compartment_id=comp))
    assert admin.get_stream_pool(p.id).data.name == "pool"
    assert sorted(x.name for x in admin.list_stream_pools(comp).data) == ["pool", "pool2"]

    admin.update_stream_pool(p.id, M.UpdateStreamPoolDetails(freeform_tags={"a": "b"}))
    assert admin.get_stream_pool(p.id).data.freeform_tags == {"a": "b"}

    s = admin.create_stream(M.CreateStreamDetails(name="in-pool", partitions=1, stream_pool_id=p.id)).data
    assert s.stream_pool_id == p.id
    assert [x.name for x in admin.list_streams(compartment_id=comp, stream_pool_id=p.id).data] == ["in-pool"]

    with pytest.raises(oci.exceptions.ServiceError) as e:
        admin.delete_stream_pool(p.id)
    assert e.value.status == 409
    admin.delete_stream(s.id)
    admin.delete_stream_pool(p.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        admin.get_stream_pool(p.id)
    assert e.value.status == 404


def test_work_request(admin, comp):
    if not hasattr(admin, "get_work_request"):
        pytest.skip("SDK predates StreamAdminClient.get_work_request")
    r = admin.create_stream(M.CreateStreamDetails(name="wr", partitions=1, compartment_id=comp))
    wr = admin.get_work_request(r.headers["opc-work-request-id"]).data
    assert wr.status == "SUCCEEDED" and wr.operation_type == "CREATE_STREAM"
