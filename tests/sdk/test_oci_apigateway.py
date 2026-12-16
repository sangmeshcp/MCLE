# verifies(L2): oci/apigateway: CreateGateway, GetGateway, ListGateways, UpdateGateway, DeleteGateway
# verifies(L2): oci/apigateway: CreateDeployment, GetDeployment, ListDeployments, UpdateDeployment, DeleteDeployment
# verifies(L2): oci/apigateway: GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.apigateway.models


@pytest.fixture
def clients(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return {"gw": oci.apigateway.GatewayClient(cfg, signer=signer, service_endpoint=mcle),
            "dep": oci.apigateway.DeploymentClient(cfg, signer=signer, service_endpoint=mcle),
            "wr": oci.apigateway.WorkRequestsClient(cfg, signer=signer, service_endpoint=mcle),
            "net": oci.core.VirtualNetworkClient(cfg, signer=signer, service_endpoint=mcle)}


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def subnet(net, comp):
    vcn = net.create_vcn(oci.core.models.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16")).data
    return net.create_subnet(oci.core.models.CreateSubnetDetails(
        compartment_id=comp, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data.id


def spec(path="/hello"):
    return M.ApiSpecification(routes=[M.ApiSpecificationRoute(
        path=path, methods=["GET"], backend=M.StockResponseBackend(status=200, body="ok"))])


def wait(c, resp):
    wr = c["wr"].get_work_request(resp.headers["opc-work-request-id"]).data
    assert wr.status == "SUCCEEDED"
    return wr


def test_gateways_and_deployments(clients, comp):
    gws, deps = clients["gw"], clients["dep"]
    sn = subnet(clients["net"], comp)
    r = gws.create_gateway(M.CreateGatewayDetails(endpoint_type="PUBLIC", compartment_id=comp, subnet_id=sn,
                                                  display_name="edge", freeform_tags={"a": "1"}))
    wr = wait(clients, r)
    assert wr.operation_type == "CREATE_GATEWAY"
    assert clients["wr"].list_work_request_errors(wr.id).data.items == []
    assert clients["wr"].list_work_request_logs(wr.id).data.items == []
    gid = wr.resources[0].identifier
    g = gws.get_gateway(gid).data
    assert g.id == gid and g.display_name == "edge" and g.lifecycle_state == "ACTIVE" and g.subnet_id == sn
    assert g.hostname and g.freeform_tags == {"a": "1"}
    assert [x.id for x in gws.list_gateways(comp).data.items] == [gid]
    assert gws.list_gateways(comp, display_name="other").data.items == []

    gws.update_gateway(gid, M.UpdateGatewayDetails(display_name="edge2"))
    assert gws.get_gateway(gid).data.display_name == "edge2"

    r = deps.create_deployment(M.CreateDeploymentDetails(gateway_id=gid, compartment_id=comp, path_prefix="/v1",
                                                         display_name="api", specification=spec()))
    did = wait(clients, r).resources[0].identifier
    d = deps.get_deployment(did).data
    assert d.id == did and d.gateway_id == gid and d.path_prefix == "/v1" and d.endpoint.startswith("https://")
    assert d.endpoint.endswith("/v1") and d.specification.routes[0].path == "/hello"
    assert [x.id for x in deps.list_deployments(comp, gateway_id=gid).data.items] == [did]

    with pytest.raises(oci.exceptions.ServiceError) as e:
        deps.create_deployment(M.CreateDeploymentDetails(gateway_id=gid, compartment_id=comp, path_prefix="/v1",
                                                         specification=spec()))
    assert e.value.status == 409

    deps.update_deployment(did, M.UpdateDeploymentDetails(display_name="api2", specification=spec("/changed")))
    d = deps.get_deployment(did).data
    assert d.display_name == "api2" and d.specification.routes[0].path == "/changed"

    with pytest.raises(oci.exceptions.ServiceError) as e:
        gws.delete_gateway(gid)
    assert e.value.status == 409
    wait(clients, deps.delete_deployment(did))
    assert deps.list_deployments(comp, gateway_id=gid).data.items == []
    wait(clients, gws.delete_gateway(gid))
    assert gws.list_gateways(comp).data.items == []

    for call, arg in ((gws.get_gateway, "ocid1.apigateway.oc1..nope"), (deps.get_deployment, "ocid1.apideployment.oc1..nope")):
        with pytest.raises(oci.exceptions.ServiceError) as e:
            call(arg)
        assert e.value.status == 404
