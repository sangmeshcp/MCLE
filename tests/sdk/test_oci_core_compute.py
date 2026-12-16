# verifies(L2): oci/core: LaunchInstance, GetInstance, ListInstances, UpdateInstance, TerminateInstance, InstanceAction
# verifies(L2): oci/core: ListImages, GetImage, ListShapes
# verifies(L2): oci/core: AttachVnic, DetachVnic, GetVnicAttachment, ListVnicAttachments, GetVnic, UpdateVnic
# verifies(L2): oci/core: GetPrivateIp, ListPrivateIps, UpdatePrivateIp, ListIpv6s
# verifies(L2): oci/core: GetBootVolume, ListBootVolumes, UpdateBootVolume, DeleteBootVolume, GetBootVolumeAttachment, ListBootVolumeAttachments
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


def launch(compute, comp, subnet, name="vm"):
    return compute.launch_instance(M.LaunchInstanceDetails(
        compartment_id=comp, availability_domain="AD-1", shape="VM.Standard.E4.Flex",
        shape_config=M.LaunchInstanceShapeConfigDetails(ocpus=2, memory_in_gbs=8), display_name=name,
        source_details=M.InstanceSourceViaImageDetails(image_id=compute.list_images(comp).data[0].id),
        create_vnic_details=M.CreateVnicDetails(subnet_id=subnet.id, assign_public_ip=False))).data


def test_catalogue(compute, comp):
    images = compute.list_images(comp).data
    assert images and images[0].operating_system
    assert compute.get_image(images[0].id).data.id == images[0].id
    assert "VM.Standard.E4.Flex" in [s.shape for s in compute.list_shapes(comp).data]


def test_instance_lifecycle(compute, net, block, comp, subnet):
    i = launch(compute, comp, subnet)
    assert i.id.startswith("ocid1.instance.") and i.lifecycle_state in ("RUNNING", "PROVISIONING")
    assert i.shape_config.ocpus == 2 and i.shape_config.memory_in_gbs == 8
    assert [x.id for x in compute.list_instances(comp).data] == [i.id]
    compute.update_instance(i.id, M.UpdateInstanceDetails(display_name="vm2"))
    assert compute.get_instance(i.id).data.display_name == "vm2"
    assert compute.instance_action(i.id, "STOP").data.lifecycle_state in ("STOPPING", "STOPPED")
    assert compute.get_instance(i.id).data.lifecycle_state == "STOPPED"
    compute.instance_action(i.id, "START")
    assert compute.get_instance(i.id).data.lifecycle_state == "RUNNING"

    attachments = compute.list_vnic_attachments(comp, instance_id=i.id).data
    assert len(attachments) == 1
    att = compute.get_vnic_attachment(attachments[0].id).data
    vnic = net.get_vnic(att.vnic_id).data
    assert vnic.subnet_id == subnet.id and vnic.is_primary and vnic.private_ip
    net.update_vnic(vnic.id, M.UpdateVnicDetails(display_name="nic"))
    assert net.get_vnic(vnic.id).data.display_name == "nic"

    ips = net.list_private_ips(vnic_id=vnic.id).data
    assert [p.ip_address for p in ips] == [vnic.private_ip]
    net.update_private_ip(ips[0].id, M.UpdatePrivateIpDetails(display_name="primary"))
    assert net.get_private_ip(ips[0].id).data.display_name == "primary"
    assert net.list_ipv6s(vnic_id=vnic.id).data == []

    second = compute.attach_vnic(M.AttachVnicDetails(
        instance_id=i.id, create_vnic_details=M.CreateVnicDetails(subnet_id=subnet.id))).data
    assert len(compute.list_vnic_attachments(comp, instance_id=i.id).data) == 2
    compute.detach_vnic(second.id)
    assert len(compute.list_vnic_attachments(comp, instance_id=i.id).data) == 1

    boots = block.list_boot_volumes(availability_domain="AD-1", compartment_id=comp).data
    assert len(boots) == 1
    boot = block.get_boot_volume(boots[0].id).data
    block.update_boot_volume(boot.id, M.UpdateBootVolumeDetails(display_name="root"))
    assert block.get_boot_volume(boot.id).data.display_name == "root"
    battachments = compute.list_boot_volume_attachments(availability_domain="AD-1", compartment_id=comp, instance_id=i.id).data
    assert [b.boot_volume_id for b in battachments] == [boot.id]
    assert compute.get_boot_volume_attachment(battachments[0].id).data.instance_id == i.id

    compute.terminate_instance(i.id, preserve_boot_volume=True)
    not_found(compute.get_instance, i.id)
    assert block.get_boot_volume(boot.id).data.id == boot.id
    block.delete_boot_volume(boot.id)
    not_found(block.get_boot_volume, boot.id)
