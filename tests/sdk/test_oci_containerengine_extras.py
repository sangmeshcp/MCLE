# verifies(L2): oci/containerengine: InstallAddon, GetAddon, ListAddons, UpdateAddon, DisableAddon, ListAddonOptions, ListWorkRequests
# verifies(L2): oci/containerengine: CreateVirtualNodePool, GetVirtualNodePool, ListVirtualNodePools, UpdateVirtualNodePool, DeleteVirtualNodePool, ListVirtualNodes, DeleteNode
import oci
import pytest

from test_oci_iam_compartments import Tenant, enforce

COMP = "ocid1.compartment.oc1..c"


def status(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status


def test_addons_and_node_pools(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    kw = {"signer": t.admin, "service_endpoint": mcle}
    net = oci.core.VirtualNetworkClient(t.cfg, **kw)
    ce = oci.container_engine.ContainerEngineClient(t.cfg, **kw)
    V, M = oci.core.models, oci.container_engine.models
    vcn = net.create_vcn(V.CreateVcnDetails(compartment_id=COMP, cidr_block="10.0.0.0/16")).data
    subnet = net.create_subnet(V.CreateSubnetDetails(compartment_id=COMP, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data
    ce.create_cluster(M.CreateClusterDetails(compartment_id=COMP, name="c", vcn_id=vcn.id, kubernetes_version="v1.33.1"))
    cluster = ce.list_clusters(COMP).data[0].id

    assert "CertManager" in [o.name for o in ce.list_addon_options("v1.33.1").data]
    ce.install_addon(cluster, M.InstallAddonDetails(addon_name="CertManager"))
    assert status(ce.install_addon, cluster, M.InstallAddonDetails(addon_name="CertManager")) == 409
    got = ce.get_addon(cluster, "CertManager").data
    assert got.version is None and got.current_installed_version
    ce.update_addon(cluster, "CertManager", M.UpdateAddonDetails(version="v1.0.0"))
    assert ce.get_addon(cluster, "CertManager").data.version == "v1.0.0"
    assert [a.name for a in ce.list_addons(cluster).data] == ["CertManager"]
    ce.disable_addon(cluster, "CertManager", True)
    assert status(ce.get_addon, cluster, "CertManager") == 404

    placement = [M.PlacementConfiguration(availability_domain="AD-1", subnet_id=subnet.id)]
    ce.create_virtual_node_pool(M.CreateVirtualNodePoolDetails(
        compartment_id=COMP, cluster_id=cluster, display_name="v", size=2,
        placement_configurations=placement, pod_configuration=M.PodConfiguration(subnet_id=subnet.id, shape="Pod.Standard.E4.Flex")))
    [vp] = ce.list_virtual_node_pools(COMP, cluster_id=cluster).data
    assert len(ce.list_virtual_nodes(vp.id).data) == 2
    ce.update_virtual_node_pool(vp.id, M.UpdateVirtualNodePoolDetails(size=1))
    assert ce.get_virtual_node_pool(vp.id).data.size == 1
    ce.delete_virtual_node_pool(vp.id)

    ce.create_node_pool(M.CreateNodePoolDetails(
        compartment_id=COMP, cluster_id=cluster, name="p", node_shape="VM.Standard.E4.Flex",
        node_config_details=M.CreateNodePoolNodeConfigDetails(size=2, placement_configs=[
            M.NodePoolPlacementConfigDetails(availability_domain="AD-1", subnet_id=subnet.id)])))
    pool = ce.list_node_pools(COMP).data[0].id
    node = ce.get_node_pool(pool).data.nodes[0].id

    viewer = oci.container_engine.ContainerEngineClient(
        t.cfg, signer=t.principal("ceview", "Allow group {group} to read cluster-node-pools in tenancy")[1],
        service_endpoint=mcle)
    enforce(mcle)
    try:
        assert viewer.get_node_pool(pool).data.id == pool
        assert status(viewer.delete_node, pool, node) == 404
    finally:
        enforce(mcle, "audit")
    ce.delete_node(pool, node)
    assert [n.id for n in ce.get_node_pool(pool).data.nodes].count(node) == 0
    assert ce.list_work_requests(COMP).data
