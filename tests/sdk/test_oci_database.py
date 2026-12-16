# verifies(L2): oci/database: CreateAutonomousDatabase, GetAutonomousDatabase, ListAutonomousDatabases, UpdateAutonomousDatabase, DeleteAutonomousDatabase
# verifies(L2): oci/database: StartAutonomousDatabase, StopAutonomousDatabase, GenerateAutonomousDatabaseWallet
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.database.models


@pytest.fixture
def db(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return oci.database.DatabaseClient(cfg, signer=signer, service_endpoint=mcle)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def test_autonomous_database_lifecycle(db, comp):
    d = db.create_autonomous_database(M.CreateAutonomousDatabaseDetails(
        compartment_id=comp, db_name="appdb", display_name="App DB", cpu_core_count=1, data_storage_size_in_tbs=1,
        admin_password="Welcome_12345#", db_workload="OLTP", freeform_tags={"env": "t"})).data
    assert d.db_name == "appdb" and d.display_name == "App DB" and d.compartment_id == comp
    assert d.lifecycle_state in ("PROVISIONING", "AVAILABLE") and d.freeform_tags == {"env": "t"}
    assert d.id.startswith("ocid1.autonomousdatabase.")

    got = db.get_autonomous_database(d.id).data
    assert got.id == d.id and got.cpu_core_count == 1 and got.lifecycle_state == "AVAILABLE"
    assert [x.id for x in db.list_autonomous_databases(comp).data] == [d.id]
    assert db.list_autonomous_databases(comp, display_name="nope").data == []
    assert db.list_autonomous_databases("ocid1.compartment.oc1..other").data == []

    up = db.update_autonomous_database(d.id, M.UpdateAutonomousDatabaseDetails(
        cpu_core_count=2, display_name="Renamed", freeform_tags={"env": "p"})).data
    assert up.cpu_core_count == 2 and up.display_name == "Renamed" and up.freeform_tags == {"env": "p"}

    stopped = db.stop_autonomous_database(d.id).data
    assert stopped.lifecycle_state in ("STOPPING", "STOPPED")
    assert db.get_autonomous_database(d.id).data.lifecycle_state == "STOPPED"
    started = db.start_autonomous_database(d.id).data
    assert started.lifecycle_state in ("STARTING", "AVAILABLE")
    assert db.get_autonomous_database(d.id).data.lifecycle_state == "AVAILABLE"

    wallet = db.generate_autonomous_database_wallet(d.id, M.GenerateAutonomousDatabaseWalletDetails(password="Wallet_12345#"))
    assert wallet.status == 200 and len(wallet.data.content) > 0

    db.delete_autonomous_database(d.id)
    gone = db.list_autonomous_databases(comp).data
    assert not gone or gone[0].lifecycle_state in ("TERMINATING", "TERMINATED")


def test_missing_database(db):
    for call in (db.get_autonomous_database, db.start_autonomous_database, db.stop_autonomous_database, db.delete_autonomous_database):
        with pytest.raises(oci.exceptions.ServiceError) as e:
            call("ocid1.autonomousdatabase.oc1..nope")
        assert e.value.status == 404
