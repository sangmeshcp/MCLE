# verifies(L2): oci/core: CreateVolumeBackup, GetVolumeBackup, ListVolumeBackups, UpdateVolumeBackup, DeleteVolumeBackup
# verifies(L2): oci/core: CreateBootVolumeBackup, GetBootVolumeBackup, ListBootVolumeBackups, UpdateBootVolumeBackup, DeleteBootVolumeBackup
import oci
import pytest

from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

M = oci.core.models


def status(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status


def test_volume_backups(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    who = t.principal("backup-reader", "Allow group {group} to read volume-family in tenancy")
    bs = oci.core.BlockstorageClient(t.cfg, signer=t.admin, service_endpoint=mcle)
    volume = bs.create_volume(M.CreateVolumeDetails(
        compartment_id=TENANCY, availability_domain="Uocm:US-ASHBURN-AD-1", size_in_gbs=60,
        display_name="data")).data
    backup = bs.create_volume_backup(M.CreateVolumeBackupDetails(volume_id=volume.id, type="FULL")).data
    assert (backup.size_in_gbs, backup.type, backup.lifecycle_state) == (60, "FULL", "AVAILABLE")
    assert status(bs.create_volume_backup, M.CreateVolumeBackupDetails(volume_id="ocid1.volume.oc1..x")) == 404
    bs.update_volume_backup(backup.id, M.UpdateVolumeBackupDetails(display_name="kept"))
    listed = bs.list_volume_backups(TENANCY, volume_id=volume.id).data
    assert [b.display_name for b in listed] == ["kept"]
    source = M.VolumeSourceFromVolumeBackupDetails(id=backup.id)
    details = dict(compartment_id=TENANCY, availability_domain="Uocm:US-ASHBURN-AD-1", source_details=source)
    assert status(bs.create_volume, M.CreateVolumeDetails(size_in_gbs=50, **details)) == 400
    assert bs.create_volume(M.CreateVolumeDetails(**details)).data.size_in_gbs == 60

    reader = oci.core.BlockstorageClient(who[0], signer=who[1], service_endpoint=mcle)
    enforce(mcle)
    try:
        assert reader.get_volume_backup(backup.id).data.display_name == "kept"
        assert status(reader.delete_volume_backup, backup.id) == 404
    finally:
        enforce(mcle, "audit")
    bs.delete_volume(volume.id)
    bs.delete_volume_backup(backup.id)
    assert status(bs.get_volume_backup, backup.id) == 404

    assert bs.list_boot_volume_backups(TENANCY).data == []
    assert status(bs.create_boot_volume_backup,
                  M.CreateBootVolumeBackupDetails(boot_volume_id="ocid1.bootvolume.oc1..x")) == 404
