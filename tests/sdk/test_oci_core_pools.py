# verifies(L2): oci/core: CreateImage, UpdateImage, DeleteImage, ChangeImageCompartment
# verifies(L2): oci/core: CaptureConsoleHistory, GetConsoleHistory, ListConsoleHistories, UpdateConsoleHistory, DeleteConsoleHistory, GetConsoleHistoryContent
# verifies(L2): oci/core: CreateInstanceConfiguration, GetInstanceConfiguration, ListInstanceConfigurations, UpdateInstanceConfiguration, DeleteInstanceConfiguration, LaunchInstanceConfiguration, ChangeInstanceConfigurationCompartment
# verifies(L2): oci/core: CreateInstancePool, GetInstancePool, ListInstancePools, UpdateInstancePool, TerminateInstancePool, StartInstancePool, StopInstancePool, ResetInstancePool, SoftresetInstancePool, SoftstopInstancePool, ChangeInstancePoolCompartment
# verifies(L2): oci/core: ListInstancePoolInstances, AttachInstancePoolInstance, GetInstancePoolInstance, DetachInstancePoolInstance, UpdateVolumeAttachment
# verifies(L2): oci/core: CreatePrivateIp, DeletePrivateIp, AddVcnCidr, ModifyVcnCidr, RemoveVcnCidr, ListNetworkSecurityGroupVnics
# verifies(L2): oci/core: ChangeVcnCompartment, ChangeSubnetCompartment, ChangeInstanceCompartment, ChangeVolumeCompartment, ChangeNetworkSecurityGroupCompartment, ChangeRouteTableCompartment
# verifies(L2): oci/core: ChangeSecurityListCompartment, ChangeInternetGatewayCompartment, ChangeNatGatewayCompartment, ChangeServiceGatewayCompartment, ChangeDhcpOptionsCompartment, ChangeDrgCompartment
# verifies(L2): oci/core: ChangeLocalPeeringGatewayCompartment, ChangePublicIpCompartment, ChangeRemotePeeringConnectionCompartment, ChangeBootVolumeCompartment, ChangeVolumeBackupCompartment, ChangeBootVolumeBackupCompartment
import oci
import pytest

from test_oci_iam_compartments import Tenant, enforce

M = oci.core.models
COMP = "ocid1.compartment.oc1..c"
OTHER = "ocid1.compartment.oc1..d"


@pytest.fixture
def env(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    kw = {"signer": t.admin, "service_endpoint": mcle}
    cfg = t.cfg
    return (oci.core.ComputeClient(cfg, **kw), oci.core.VirtualNetworkClient(cfg, **kw),
            oci.core.ComputeManagementClient(cfg, **kw), oci.core.BlockstorageClient(cfg, **kw), t, mcle)


def status(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status


def network(net, comp=COMP):
    vcn = net.create_vcn(M.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16")).data
    subnet = net.create_subnet(M.CreateSubnetDetails(compartment_id=comp, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data
    return vcn, subnet


def launch(compute, subnet, comp=COMP, **kw):
    image = compute.list_images(comp).data[0]
    return compute.launch_instance(M.LaunchInstanceDetails(
        compartment_id=comp, availability_domain="AD-1", shape="VM.Standard2.1", subnet_id=subnet.id,
        source_details=M.InstanceSourceViaImageDetails(image_id=kw.get("image_id", image.id)))).data


def test_images_console_history_and_private_ips(env):
    compute, net, _, block, _, _ = env
    vcn, subnet = network(net)
    instance = launch(compute, subnet)

    image = compute.create_image(M.CreateImageDetails(compartment_id=COMP, instance_id=instance.id,
                                                      display_name="golden")).data
    assert image.lifecycle_state == "AVAILABLE" and image.operating_system == "Oracle Linux"
    assert image.id in [i.id for i in compute.list_images(COMP).data]
    compute.update_image(image.id, M.UpdateImageDetails(display_name="golden-2"))
    assert compute.get_image(image.id).data.display_name == "golden-2"
    assert launch(compute, subnet, image_id=image.id).image_id == image.id
    compute.change_image_compartment(image.id, M.ChangeImageCompartmentDetails(compartment_id=OTHER))
    assert compute.get_image(image.id).data.compartment_id == OTHER
    compute.delete_image(image.id)
    assert status(compute.get_image, image.id) == 404

    history = compute.capture_console_history(M.CaptureConsoleHistoryDetails(instance_id=instance.id)).data
    assert compute.get_console_history(history.id).data.lifecycle_state == "SUCCEEDED"
    assert b"records" in compute.get_console_history_content(history.id).data
    compute.update_console_history(history.id, M.UpdateConsoleHistoryDetails(display_name="boot"))
    assert [h.display_name for h in compute.list_console_histories(COMP, instance_id=instance.id).data] == ["boot"]
    compute.delete_console_history(history.id)
    assert status(compute.get_console_history, history.id) == 404

    vnic = compute.list_vnic_attachments(COMP, instance_id=instance.id).data[0].vnic_id
    ip = net.create_private_ip(M.CreatePrivateIpDetails(vnic_id=vnic)).data
    assert not ip.is_primary and ip.ip_address.startswith("10.0.1.")
    assert status(net.create_private_ip, M.CreatePrivateIpDetails(vnic_id=vnic, ip_address=ip.ip_address)) == 409
    primary = [p for p in net.list_private_ips(vnic_id=vnic).data if p.is_primary][0]
    assert status(net.delete_private_ip, primary.id) == 409
    net.delete_private_ip(ip.id)

    nsg = net.create_network_security_group(M.CreateNetworkSecurityGroupDetails(compartment_id=COMP, vcn_id=vcn.id)).data
    net.update_vnic(vnic, M.UpdateVnicDetails(nsg_ids=[nsg.id]))
    assert [(v.vnic_id, v.resource_id) for v in net.list_network_security_group_vnics(nsg.id).data] == [(vnic, instance.id)]

    volume = block.create_volume(M.CreateVolumeDetails(compartment_id=COMP, availability_domain="AD-1", size_in_gbs=50)).data
    att = compute.attach_volume(M.AttachParavirtualizedVolumeDetails(instance_id=instance.id, volume_id=volume.id)).data
    compute.update_volume_attachment(att.id, M.UpdateVolumeAttachmentDetails(iscsi_login_state="LOGIN_SUCCEEDED"))
    assert compute.get_volume_attachment(att.id).data.iscsi_login_state == "LOGIN_SUCCEEDED"


def test_vcn_cidrs(env):
    _, net, _, _, _, _ = env
    vcn, _ = network(net)
    net.add_vcn_cidr(vcn.id, M.AddVcnCidrDetails(cidr_block="172.16.0.0/16"))
    net.modify_vcn_cidr(vcn.id, M.ModifyVcnCidrDetails(original_cidr_block="172.16.0.0/16", new_cidr_block="172.17.0.0/16"))
    assert net.get_vcn(vcn.id).data.cidr_blocks == ["10.0.0.0/16", "172.17.0.0/16"]
    assert status(net.remove_vcn_cidr, vcn.id, M.RemoveVcnCidrDetails(cidr_block="10.0.0.0/16")) == 409
    net.remove_vcn_cidr(vcn.id, M.RemoveVcnCidrDetails(cidr_block="172.17.0.0/16"))
    assert net.get_vcn(vcn.id).data.cidr_blocks == ["10.0.0.0/16"]


def test_instance_configurations_and_pools(env):
    compute, net, mgmt, _, _, _ = env
    _, subnet = network(net)
    image = compute.list_images(COMP).data[0].id
    conf = mgmt.create_instance_configuration(M.CreateInstanceConfigurationDetails(
        compartment_id=COMP, display_name="web", instance_details=M.ComputeInstanceDetails(
            launch_details=M.InstanceConfigurationLaunchInstanceDetails(
                compartment_id=COMP, shape="VM.Standard2.1",
                source_details=M.InstanceConfigurationInstanceSourceViaImageDetails(image_id=image))))).data
    assert mgmt.get_instance_configuration(conf.id).data.instance_details.launch_details.shape == "VM.Standard2.1"
    assert [c.id for c in mgmt.list_instance_configurations(COMP).data] == [conf.id]
    mgmt.update_instance_configuration(conf.id, M.UpdateInstanceConfigurationDetails(display_name="web-2"))

    one = mgmt.launch_instance_configuration(conf.id, M.ComputeInstanceDetails(
        launch_details=M.InstanceConfigurationLaunchInstanceDetails(
            availability_domain="AD-1",
            create_vnic_details=M.InstanceConfigurationCreateVnicDetails(subnet_id=subnet.id)))).data
    assert one.lifecycle_state == "RUNNING"

    pool = mgmt.create_instance_pool(M.CreateInstancePoolDetails(
        compartment_id=COMP, instance_configuration_id=conf.id, size=2, placement_configurations=[
            M.CreateInstancePoolPlacementConfigurationDetails(availability_domain="AD-1", primary_subnet_id=subnet.id)])).data
    assert pool.lifecycle_state == "RUNNING" and pool.size == 2
    assert [p.id for p in mgmt.list_instance_pools(COMP).data] == [pool.id]
    members = mgmt.list_instance_pool_instances(COMP, pool.id).data
    assert len(members) == 2 and all(compute.get_instance(m.id).data.lifecycle_state == "RUNNING" for m in members)
    mgmt.update_instance_pool(pool.id, M.UpdateInstancePoolDetails(size=1))
    assert len(mgmt.list_instance_pool_instances(COMP, pool.id).data) == 1

    mgmt.stop_instance_pool(pool.id)
    assert mgmt.get_instance_pool(pool.id).data.lifecycle_state == "STOPPED"
    mgmt.start_instance_pool(pool.id)
    mgmt.reset_instance_pool(pool.id)
    mgmt.softreset_instance_pool(pool.id)
    mgmt.softstop_instance_pool(pool.id)

    mgmt.attach_instance_pool_instance(pool.id, M.AttachInstancePoolInstanceDetails(instance_id=one.id))
    assert mgmt.get_instance_pool_instance(pool.id, one.id).data.instance_pool_id == pool.id
    assert mgmt.get_instance_pool(pool.id).data.size == 2
    mgmt.detach_instance_pool_instance(pool.id, M.DetachInstancePoolInstanceDetails(
        instance_id=one.id, is_decrement_size=True, is_auto_terminate=False))
    assert mgmt.get_instance_pool(pool.id).data.size == 1 and compute.get_instance(one.id).data

    mgmt.change_instance_pool_compartment(pool.id, M.ChangeInstancePoolCompartmentDetails(compartment_id=OTHER))
    mgmt.change_instance_configuration_compartment(
        conf.id, M.ChangeInstanceConfigurationCompartmentDetails(compartment_id=OTHER))
    member = mgmt.list_instance_pool_instances(OTHER, pool.id).data[0].id
    mgmt.terminate_instance_pool(pool.id)
    assert status(compute.get_instance, member) == 404 and status(mgmt.get_instance_pool, pool.id) == 404
    mgmt.delete_instance_configuration(conf.id)


def test_compartment_moves(env):
    compute, net, _, block, _, _ = env
    vcn, subnet = network(net)
    instance = launch(compute, subnet)
    volume = block.create_volume(M.CreateVolumeDetails(compartment_id=COMP, availability_domain="AD-1", size_in_gbs=50)).data
    boot = block.list_boot_volumes(availability_domain="AD-1", compartment_id=COMP).data[0]
    backup = block.create_volume_backup(M.CreateVolumeBackupDetails(volume_id=volume.id)).data
    boot_backup = block.create_boot_volume_backup(M.CreateBootVolumeBackupDetails(boot_volume_id=boot.id)).data
    make = lambda op, details, **kw: op(details(compartment_id=COMP, **kw)).data
    nsg = make(net.create_network_security_group, M.CreateNetworkSecurityGroupDetails, vcn_id=vcn.id)
    rt = make(net.create_route_table, M.CreateRouteTableDetails, vcn_id=vcn.id, route_rules=[])
    sl = make(net.create_security_list, M.CreateSecurityListDetails, vcn_id=vcn.id,
              egress_security_rules=[], ingress_security_rules=[])
    ig = make(net.create_internet_gateway, M.CreateInternetGatewayDetails, vcn_id=vcn.id, is_enabled=True)
    nat = make(net.create_nat_gateway, M.CreateNatGatewayDetails, vcn_id=vcn.id)
    sgw = make(net.create_service_gateway, M.CreateServiceGatewayDetails, vcn_id=vcn.id, services=[])
    dhcp = make(net.create_dhcp_options, M.CreateDhcpDetails, vcn_id=vcn.id, options=[])
    drg = make(net.create_drg, M.CreateDrgDetails)
    lpg = make(net.create_local_peering_gateway, M.CreateLocalPeeringGatewayDetails, vcn_id=vcn.id)
    ip = make(net.create_public_ip, M.CreatePublicIpDetails, lifetime="RESERVED")
    rpc = make(net.create_remote_peering_connection, M.CreateRemotePeeringConnectionDetails, drg_id=drg.id)

    for client, noun, ident, getter in [
        (net, "vcn", vcn.id, "get_vcn"), (net, "subnet", subnet.id, "get_subnet"),
        (compute, "instance", instance.id, "get_instance"), (block, "volume", volume.id, "get_volume"),
        (block, "boot_volume", boot.id, "get_boot_volume"), (block, "volume_backup", backup.id, "get_volume_backup"),
        (block, "boot_volume_backup", boot_backup.id, "get_boot_volume_backup"),
        (net, "network_security_group", nsg.id, "get_network_security_group"),
        (net, "route_table", rt.id, "get_route_table"), (net, "security_list", sl.id, "get_security_list"),
        (net, "internet_gateway", ig.id, "get_internet_gateway"), (net, "nat_gateway", nat.id, "get_nat_gateway"),
        (net, "service_gateway", sgw.id, "get_service_gateway"), (net, "dhcp_options", dhcp.id, "get_dhcp_options"),
        (net, "drg", drg.id, "get_drg"), (net, "local_peering_gateway", lpg.id, "get_local_peering_gateway"),
        (net, "public_ip", ip.id, "get_public_ip"),
        (net, "remote_peering_connection", rpc.id, "get_remote_peering_connection"),
    ]:
        title = "".join(w.title() for w in noun.split("_"))
        details = getattr(M, f"Change{title}CompartmentDetails")
        getattr(client, f"change_{noun}_compartment")(ident, details(compartment_id=OTHER))
        assert getattr(client, getter)(ident).data.compartment_id == OTHER, noun


def test_pools_enforced(env):
    _, _, _, _, t, mcle = env
    cfg = t.cfg
    viewer = oci.core.ComputeManagementClient(
        cfg, signer=t.principal("viewer", "Allow group {group} to inspect instance-family in tenancy")[1],
        service_endpoint=mcle)
    enforce(mcle)
    try:
        assert viewer.list_instance_pools(COMP).data == []
        assert status(viewer.create_instance_configuration, M.CreateInstanceConfigurationDetails(
            compartment_id=COMP, instance_details=M.ComputeInstanceDetails())) == 404
    finally:
        enforce(mcle, "audit")
