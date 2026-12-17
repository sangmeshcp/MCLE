# verifies(L2): oci/core: CreateVolume, GetVolume, ListVolumes, UpdateVolume, DeleteVolume
# verifies(L2): oci/core: AttachVolume, DetachVolume, GetVolumeAttachment, ListVolumeAttachments
# verifies(L2): oci/core: ListVolumeBackupPolicies, GetVolumeBackupPolicy, CreateVolumeBackupPolicyAssignment, GetVolumeBackupPolicyAssignment, GetVolumeBackupPolicyAssetAssignment, DeleteVolumeBackupPolicyAssignment
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.core.models


@pytest.fixture
def cfg_signer(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    return cfg, oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))


@pytest.fixture
def net(mcle, cfg_signer):
    return oci.core.VirtualNetworkClient(cfg_signer[0], signer=cfg_signer[1], service_endpoint=mcle)


@pytest.fixture
def compute(mcle, cfg_signer):
    return oci.core.ComputeClient(cfg_signer[0], signer=cfg_signer[1], service_endpoint=mcle)


@pytest.fixture
def block(mcle, cfg_signer):
    return oci.core.BlockstorageClient(cfg_signer[0], signer=cfg_signer[1], service_endpoint=mcle)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def not_found(call, *args):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        call(*args)
    assert e.value.status == 404


@pytest.fixture
def subnet(net, comp):
    v = net.create_vcn(M.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16")).data
    return net.create_subnet(M.CreateSubnetDetails(compartment_id=comp, vcn_id=v.id, cidr_block="10.0.1.0/24")).data


def test_volume_attachment_and_backup_policy(compute, block, net, comp, subnet):
    inst = compute.launch_instance(M.LaunchInstanceDetails(
        compartment_id=comp, availability_domain="AD-1", shape="VM.Standard2.1",
        source_details=M.InstanceSourceViaImageDetails(image_id=compute.list_images(comp).data[0].id),
        create_vnic_details=M.CreateVnicDetails(subnet_id=subnet.id))).data
    v = block.create_volume(M.CreateVolumeDetails(
        compartment_id=comp, availability_domain="AD-1", size_in_gbs=50, display_name="data")).data
    assert v.id.startswith("ocid1.volume.") and v.size_in_gbs == 50 and v.lifecycle_state == "AVAILABLE"
    assert [x.id for x in block.list_volumes(compartment_id=comp).data] == [v.id]
    block.update_volume(v.id, M.UpdateVolumeDetails(display_name="data2", size_in_gbs=100))
    got = block.get_volume(v.id).data
    assert got.display_name == "data2" and got.size_in_gbs == 100

    a = compute.attach_volume(M.AttachParavirtualizedVolumeDetails(instance_id=inst.id, volume_id=v.id)).data
    assert a.id.startswith("ocid1.volumeattachment.") and a.volume_id == v.id and a.instance_id == inst.id
    assert compute.get_volume_attachment(a.id).data.lifecycle_state == "ATTACHED"
    assert [x.id for x in compute.list_volume_attachments(comp, instance_id=inst.id).data] == [a.id]

    policies = block.list_volume_backup_policies().data
    gold = next(p for p in policies if p.display_name == "gold")
    assert block.get_volume_backup_policy(gold.id).data.schedules
    assign = block.create_volume_backup_policy_assignment(
        M.CreateVolumeBackupPolicyAssignmentDetails(asset_id=v.id, policy_id=gold.id)).data
    assert assign.asset_id == v.id and assign.policy_id == gold.id
    assert block.get_volume_backup_policy_assignment(assign.id).data.policy_id == gold.id
    assert [x.id for x in block.get_volume_backup_policy_asset_assignment(v.id).data] == [assign.id]
    block.delete_volume_backup_policy_assignment(assign.id)
    assert block.get_volume_backup_policy_asset_assignment(v.id).data == []

    compute.detach_volume(a.id)
    assert compute.list_volume_attachments(comp, instance_id=inst.id).data == []
    block.delete_volume(v.id)
    not_found(block.get_volume, v.id)
    compute.terminate_instance(inst.id)
