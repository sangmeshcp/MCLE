# verifies(L2): oci/filestorage: CreateFileSystem, GetFileSystem, ListFileSystems, UpdateFileSystem, DeleteFileSystem, ChangeFileSystemCompartment
# verifies(L2): oci/filestorage: CreateMountTarget, GetMountTarget, ListMountTargets, UpdateMountTarget, DeleteMountTarget, ChangeMountTargetCompartment
# verifies(L2): oci/filestorage: ListExportSets, GetExportSet, UpdateExportSet
# verifies(L2): oci/filestorage: CreateExport, GetExport, ListExports, UpdateExport, DeleteExport
# verifies(L2): oci/filestorage: CreateSnapshot, GetSnapshot, ListSnapshots, UpdateSnapshot, DeleteSnapshot
"""OCI File Storage with the OCI SDK."""
import uuid

import oci
import pytest
from conftest import start
from test_oci_iam import TENANCY, signer
from test_oci_iam_compartments import Tenant, enforce

M = oci.file_storage.models
AD = "Uocm:US-ASHBURN-AD-1"
NO_RETRY = oci.retry.NoneRetryStrategy()


def client(cfg, sig, url):
    return oci.file_storage.FileStorageClient(cfg, signer=sig, service_endpoint=url, retry_strategy=NO_RETRY)


@pytest.fixture
def fs(mcle, tmp_path):
    cfg, sig = signer(tmp_path, "ocid1.user.oc1..admin")
    net = oci.core.VirtualNetworkClient(cfg, signer=sig, service_endpoint=mcle)
    return client(cfg, sig, mcle), net


def refused(status, call, *args, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        call(*args, **kw)
    assert e.value.status == status, e.value
    return e.value


def subnet(net, comp):
    vcn = net.create_vcn(oci.core.models.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16")).data
    return vcn.id, net.create_subnet(oci.core.models.CreateSubnetDetails(
        compartment_id=comp, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data.id


def test_share_a_file_system(fs):
    files, net = fs
    comp, other = (f"ocid1.compartment.oc1..{uuid.uuid4().hex[:8]}" for _ in range(2))
    vcn, net_id = subnet(net, comp)

    refused(400, files.create_file_system, M.CreateFileSystemDetails(
        compartment_id=comp, availability_domain=AD, kms_key_id="ocid1.key.oc1..k"))
    made = files.create_file_system(M.CreateFileSystemDetails(
        compartment_id=comp, availability_domain=AD, display_name="data", freeform_tags={"a": "b"})).data
    assert made.lifecycle_state == "ACTIVE" and made.id.startswith("ocid1.filesystem.")
    assert files.get_file_system(made.id).data.display_name == "data"
    assert [f.id for f in files.list_file_systems(comp, AD).data] == [made.id]
    files.update_file_system(made.id, M.UpdateFileSystemDetails(display_name="renamed"))
    assert files.get_file_system(made.id).data.display_name == "renamed"

    refused(404, files.create_mount_target, M.CreateMountTargetDetails(
        compartment_id=comp, availability_domain=AD, subnet_id="ocid1.subnet.oc1..none"))
    target = files.create_mount_target(M.CreateMountTargetDetails(
        compartment_id=comp, availability_domain=AD, subnet_id=net_id, display_name="mt")).data
    assert target.export_set_id and target.private_ip_ids == []
    assert files.get_mount_target(target.id).data.subnet_id == net_id
    assert [t.id for t in files.list_mount_targets(comp, AD).data] == [target.id]
    files.update_mount_target(target.id, M.UpdateMountTargetDetails(display_name="edge"))
    assert files.get_mount_target(target.id).data.display_name == "edge"

    export_set = files.get_export_set(target.export_set_id).data
    assert export_set.vcn_id == vcn and [s.id for s in files.list_export_sets(comp, AD).data] == [export_set.id]
    files.update_export_set(export_set.id, M.UpdateExportSetDetails(max_fs_stat_bytes=1 << 40))
    assert files.get_export_set(export_set.id).data.max_fs_stat_bytes == 1 << 40

    def export(path, **kw):
        return files.create_export(M.CreateExportDetails(
            export_set_id=export_set.id, file_system_id=made.id, path=path, **kw))

    refused(400, export, "data")
    shared = export("/data").data
    assert (shared.export_options[0].source, shared.export_options[0].require_privileged_source_port,
            shared.export_options[0].identity_squash) == ("0.0.0.0/0", False, "NONE")
    refused(409, export, "/data")
    only = export("/ro", export_options=[M.ClientOptions(source="10.0.0.0/8", access="READ_ONLY")]).data
    assert (only.export_options[0].identity_squash, only.export_options[0].anonymous_uid) == ("ROOT", 65534)
    files.update_export(only.id, M.UpdateExportDetails(export_options=[M.ClientOptions(source="10.1.0.0/16")]))
    assert files.get_export(only.id).data.export_options[0].access == "READ_WRITE"
    page = files.list_exports(compartment_id=comp, limit=1)
    assert len(page.data) == 1 and page.has_next_page
    assert len(files.list_exports(export_set_id=export_set.id).data) == 2

    snap = files.create_snapshot(M.CreateSnapshotDetails(file_system_id=made.id, name="monday")).data
    refused(409, files.create_snapshot, M.CreateSnapshotDetails(file_system_id=made.id, name="monday"))
    assert files.get_snapshot(snap.id).data.snapshot_type == "USER"
    files.update_snapshot(snap.id, M.UpdateSnapshotDetails(freeform_tags={"keep": "yes"}))
    assert [s.freeform_tags for s in files.list_snapshots(file_system_id=made.id).data] == [{"keep": "yes"}]
    files.delete_snapshot(snap.id)
    assert files.get_snapshot(snap.id).data.lifecycle_state == "DELETED"
    assert files.list_snapshots(file_system_id=made.id).data == []

    files.change_file_system_compartment(made.id, M.ChangeFileSystemCompartmentDetails(compartment_id=other))
    assert [f.id for f in files.list_file_systems(other, AD).data] == [made.id]
    files.change_mount_target_compartment(
        target.id, M.ChangeMountTargetCompartmentDetails(compartment_id=other))
    assert files.get_mount_target(target.id).data.compartment_id == other
    assert files.get_export_set(export_set.id).data.compartment_id == other

    refused(409, files.delete_file_system, made.id)
    files.delete_export(shared.id)
    assert files.get_export(shared.id).data.lifecycle_state == "DELETED"
    files.delete_mount_target(target.id)
    assert files.get_mount_target(target.id).data.lifecycle_state == "DELETED"
    assert files.get_export(only.id).data.lifecycle_state == "DELETED"
    assert files.get_export_set(export_set.id).data.lifecycle_state == "DELETED"
    files.delete_file_system(made.id)
    assert files.get_file_system(made.id).data.lifecycle_state == "DELETED"
    refused(404, files.delete_file_system, made.id)


def test_file_family_policies(tmp_path):
    for url in start():
        tenant = Tenant(url, tmp_path)
        comp = tenant.compartment(TENANCY, "files")
        manager = client(*tenant.principal("managers", "Allow group {group} to manage file-family in tenancy"), url)
        reader = client(*tenant.principal("readers", "Allow group {group} to read file-systems in tenancy"), url)
        enforce(url)
        made = manager.create_file_system(M.CreateFileSystemDetails(compartment_id=comp, availability_domain=AD)).data
        manager.create_snapshot(M.CreateSnapshotDetails(file_system_id=made.id, name="s"))
        assert reader.get_file_system(made.id).data.id == made.id
        assert len(reader.list_snapshots(file_system_id=made.id).data) == 1
        refused(404, reader.delete_file_system, made.id)
        refused(404, reader.create_snapshot, M.CreateSnapshotDetails(file_system_id=made.id, name="t"))
