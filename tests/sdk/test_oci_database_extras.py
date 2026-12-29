# verifies(L2): oci/database: ChangeAutonomousDatabaseCompartment, RestartAutonomousDatabase, GetAutonomousDatabaseWallet, UpdateAutonomousDatabaseWallet
# verifies(L2): oci/database: ListAutonomousDbVersions, ListAutonomousDatabaseCharacterSets
# verifies(L2): oci/database: CreateAutonomousDatabaseBackup, GetAutonomousDatabaseBackup, ListAutonomousDatabaseBackups, DeleteAutonomousDatabaseBackup
import oci
import pytest

from test_oci_iam_compartments import Tenant, enforce

COMP = "ocid1.compartment.oc1..c"
OTHER = "ocid1.compartment.oc1..d"


def test_autonomous_database_extras(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    db = oci.database.DatabaseClient(t.cfg, signer=t.admin, service_endpoint=mcle)
    M = oci.database.models
    adb = db.create_autonomous_database(M.CreateAutonomousDatabaseDetails(
        compartment_id=COMP, db_name="adb1", admin_password="Welcome#12345", cpu_core_count=1,
        data_storage_size_in_tbs=1)).data
    assert db.restart_autonomous_database(adb.id).data.id == adb.id
    db.update_autonomous_database_wallet(adb.id, M.UpdateAutonomousDatabaseWalletDetails(should_rotate=True))
    assert db.get_autonomous_database_wallet(adb.id).data.time_rotated
    assert "19c" in [v.version for v in db.list_autonomous_db_versions(COMP).data]
    assert "AL32UTF8" in [c.name for c in db.list_autonomous_database_character_sets().data]

    backup = db.create_autonomous_database_backup(M.CreateAutonomousDatabaseBackupDetails(
        autonomous_database_id=adb.id, display_name="b")).data
    assert db.get_autonomous_database_backup(backup.id).data.compartment_id == COMP
    assert [b.id for b in db.list_autonomous_database_backups(autonomous_database_id=adb.id).data] == [backup.id]

    viewer = oci.database.DatabaseClient(
        t.cfg, signer=t.principal("adbview", "Allow group {group} to read autonomous-databases in tenancy")[1],
        service_endpoint=mcle)
    enforce(mcle)
    try:
        assert viewer.get_autonomous_database_wallet(adb.id).data.lifecycle_state == "ACTIVE"
        with pytest.raises(oci.exceptions.ServiceError) as e:
            viewer.delete_autonomous_database_backup(backup.id)
        assert e.value.status == 404
    finally:
        enforce(mcle, "audit")

    db.delete_autonomous_database_backup(backup.id)
    db.change_autonomous_database_compartment(M.ChangeCompartmentDetails(compartment_id=OTHER), adb.id)
    assert db.get_autonomous_database(adb.id).data.compartment_id == OTHER
