# verifies(L2): oci/monitoring: CreateAlarm, GetAlarm, ListAlarms, UpdateAlarm, DeleteAlarm
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.monitoring.models


@pytest.fixture
def mon(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return oci.monitoring.MonitoringClient(cfg, signer=signer, service_endpoint=mcle)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:12]


def alarm(comp, name, **kw):
    args = dict(display_name=name, compartment_id=comp, metric_compartment_id=comp, namespace="app_metrics",
                query="Latency[1m].max() > 500", severity="CRITICAL", destinations=["ocid1.onstopic.oc1..t"],
                is_enabled=True)
    return M.CreateAlarmDetails(**{**args, **kw})


def test_alarm_lifecycle(mon, comp):
    a = mon.create_alarm(alarm(comp, "slow")).data
    mon.create_alarm(alarm(comp, "errors", severity="WARNING", query="Errors[1m].sum() > 5"))
    assert a.id.startswith("ocid1.alarm.") and a.lifecycle_state == "ACTIVE" and a.severity == "CRITICAL"

    got = mon.get_alarm(a.id).data
    assert got.display_name == "slow" and got.query == "Latency[1m].max() > 500" and got.is_enabled

    assert sorted(x.display_name for x in mon.list_alarms(comp).data) == ["errors", "slow"]
    assert [x.display_name for x in mon.list_alarms(comp, display_name="slow").data] == ["slow"]

    mon.update_alarm(a.id, M.UpdateAlarmDetails(severity="INFO", is_enabled=False, query="Latency[1m].max() > 900"))
    got = mon.get_alarm(a.id).data
    assert got.severity == "INFO" and not got.is_enabled and got.query == "Latency[1m].max() > 900"

    mon.delete_alarm(a.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        mon.get_alarm(a.id)
    assert e.value.status == 404
    assert [x.display_name for x in mon.list_alarms(comp).data] == ["errors"]
