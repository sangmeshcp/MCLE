# verifies(L2): oci/logging: CreateLogGroup, GetLogGroup, ListLogGroups, UpdateLogGroup, DeleteLogGroup
# verifies(L2): oci/logging: CreateLog, GetLog, ListLogs, UpdateLog, DeleteLog
# verifies(L2): oci/logging: GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.logging.models


@pytest.fixture
def lg(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return oci.logging.LoggingManagementClient(cfg, signer=signer, service_endpoint=mcle)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def done(lg, resp):
    wr = lg.get_work_request(resp.headers["opc-work-request-id"]).data
    assert wr.status == "SUCCEEDED"
    return wr


def test_log_groups(lg, comp):
    r = lg.create_log_group(M.CreateLogGroupDetails(compartment_id=comp, display_name="app", description="d", freeform_tags={"a": "1"}))
    assert r.status == 202
    wr = done(lg, r)
    assert wr.operation_type == "CREATE_LOG_GROUP"
    assert lg.list_work_request_errors(wr.id).data == [] and isinstance(lg.list_work_request_logs(wr.id).data, list)

    groups = lg.list_log_groups(comp).data
    assert [g.display_name for g in groups] == ["app"]
    gid = groups[0].id
    g = lg.get_log_group(gid).data
    assert g.id == gid and g.description == "d" and g.compartment_id == comp and g.freeform_tags == {"a": "1"}
    assert lg.list_log_groups(comp, display_name="other").data == []

    lg.update_log_group(gid, M.UpdateLogGroupDetails(description="new", freeform_tags={"a": "2"}))
    g = lg.get_log_group(gid).data
    assert g.description == "new" and g.freeform_tags == {"a": "2"}

    with pytest.raises(oci.exceptions.ServiceError) as e:
        lg.get_log_group("ocid1.loggroup.oc1..nope")
    assert e.value.status == 404
    done(lg, lg.delete_log_group(gid))
    assert lg.list_log_groups(comp).data == []


def test_logs(lg, comp):
    r = lg.create_log_group(M.CreateLogGroupDetails(compartment_id=comp, display_name="grp"))
    gid = lg.list_log_groups(comp).data[0].id
    done(lg, r)
    cfg = M.Configuration(source=M.OciService(service="objectstorage", resource="bucket", category="write",
                                              parameters={}), compartment_id=comp)
    r = lg.create_log(gid, M.CreateLogDetails(display_name="writes", log_type="SERVICE", is_enabled=True,
                                              retention_duration=30, configuration=cfg))
    wr = done(lg, r)
    assert wr.operation_type == "CREATE_LOG"
    logs = lg.list_logs(gid).data
    assert [x.display_name for x in logs] == ["writes"]
    lid = logs[0].id
    got = lg.get_log(gid, lid).data
    assert got.id == lid and got.log_type == "SERVICE" and got.is_enabled is True and got.retention_duration == 30
    assert lg.list_logs(gid, log_type="CUSTOM").data == []

    done(lg, lg.update_log(gid, lid, M.UpdateLogDetails(is_enabled=False, retention_duration=60, display_name="writes2")))
    got = lg.get_log(gid, lid).data
    assert got.is_enabled is False and got.retention_duration == 60 and got.display_name == "writes2"

    done(lg, lg.delete_log(gid, lid))
    assert lg.list_logs(gid).data == []
