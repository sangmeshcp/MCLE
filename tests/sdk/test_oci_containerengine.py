# verifies(L2): oci/containerengine: CreateCluster, GetCluster, ListClusters, UpdateCluster, DeleteCluster, GetClusterOptions, CreateKubeconfig
# verifies(L2): oci/containerengine: CreateNodePool, GetNodePool, ListNodePools, UpdateNodePool, DeleteNodePool, GetNodePoolOptions
# verifies(L2): oci/containerengine: GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.container_engine.models


@pytest.fixture
def clients(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return {"ce": oci.container_engine.ContainerEngineClient(cfg, signer=signer, service_endpoint=mcle),
            "net": oci.core.VirtualNetworkClient(cfg, signer=signer, service_endpoint=mcle)}


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def wait(ce, resp):
    wr = ce.get_work_request(resp.headers["opc-work-request-id"]).data
    assert wr.status == "SUCCEEDED"
    return wr


def test_clusters_and_node_pools(clients, comp):
    ce, net = clients["ce"], clients["net"]
    vcn = net.create_vcn(oci.core.models.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16")).data
    sn = net.create_subnet(oci.core.models.CreateSubnetDetails(
        compartment_id=comp, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data.id

    opts = ce.get_cluster_options("all").data
    version = opts.kubernetes_versions[-1]
    assert opts.kubernetes_versions and ce.get_node_pool_options("all").data.shapes

    r = ce.create_cluster(M.CreateClusterDetails(name="prod", compartment_id=comp, vcn_id=vcn.id, kubernetes_version=version,
                                                 endpoint_config=M.CreateClusterEndpointConfigDetails(is_public_ip_enabled=True),
                                                 freeform_tags={"a": "1"}))
    wr = wait(ce, r)
    assert wr.operation_type == "CLUSTER_CREATE"
    assert ce.list_work_request_errors(comp, wr.id).data == [] and isinstance(ce.list_work_request_logs(comp, wr.id).data, list)
    cid = wr.resources[0].identifier
    c = ce.get_cluster(cid).data
    assert c.id == cid and c.name == "prod" and c.lifecycle_state == "ACTIVE" and c.vcn_id == vcn.id
    assert c.kubernetes_version == version and c.endpoints.kubernetes and c.endpoints.public_endpoint
    assert c.freeform_tags == {"a": "1"}
    assert [x.id for x in ce.list_clusters(comp).data] == [cid]
    assert ce.list_clusters(comp, name="other").data == []
    kc = ce.create_kubeconfig(cid).data
    assert cid in kc.text and "kind: Config" in kc.text

    with pytest.raises(oci.exceptions.ServiceError) as e:
        ce.create_cluster(M.CreateClusterDetails(name="bad", compartment_id=comp, vcn_id=vcn.id, kubernetes_version="v0.1.0"))
    assert e.value.status == 400

    r = ce.create_node_pool(M.CreateNodePoolDetails(
        compartment_id=comp, cluster_id=cid, name="pool", node_shape="VM.Standard.E4.Flex",
        node_config_details=M.CreateNodePoolNodeConfigDetails(size=2, placement_configs=[
            M.NodePoolPlacementConfigDetails(availability_domain="AD-1", subnet_id=sn)])))
    pid = wait(ce, r).resources[0].identifier
    p = ce.get_node_pool(pid).data
    assert p.id == pid and p.cluster_id == cid and p.kubernetes_version == version
    assert len(p.nodes) == 2 and all(n.lifecycle_state == "ACTIVE" for n in p.nodes)
    assert [x.id for x in ce.list_node_pools(comp, cluster_id=cid).data] == [pid]

    wait(ce, ce.update_node_pool(pid, M.UpdateNodePoolDetails(name="pool2")))
    assert ce.get_node_pool(pid).data.name == "pool2"
    wait(ce, ce.update_cluster(cid, M.UpdateClusterDetails(name="prod2")))
    assert ce.get_cluster(cid).data.name == "prod2"

    wait(ce, ce.delete_node_pool(pid))
    assert ce.list_node_pools(comp, cluster_id=cid).data == []
    wait(ce, ce.delete_cluster(cid))
    assert ce.list_clusters(comp).data == []
    for call, arg in ((ce.get_cluster, "ocid1.cluster.oc1..nope"), (ce.get_node_pool, "ocid1.nodepool.oc1..nope")):
        with pytest.raises(oci.exceptions.ServiceError) as e:
            call(arg)
        assert e.value.status == 404
