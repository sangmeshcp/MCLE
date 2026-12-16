# verifies(L2): oci/loadbalancer: CreateLoadBalancer, GetLoadBalancer, ListLoadBalancers, UpdateLoadBalancer, DeleteLoadBalancer
# verifies(L2): oci/loadbalancer: GetWorkRequest, ListWorkRequests, ListShapes, ListPolicies, ListProtocols
# verifies(L2): oci/loadbalancer: GetLoadBalancerHealth, GetBackendSetHealth
# verifies(L2): oci/loadbalancer: CreateBackendSet, GetBackendSet, ListBackendSets, UpdateBackendSet, DeleteBackendSet
# verifies(L2): oci/loadbalancer: CreateBackend, GetBackend, ListBackends, UpdateBackend, DeleteBackend
# verifies(L2): oci/loadbalancer: CreateListener, UpdateListener, DeleteListener
# verifies(L2): oci/loadbalancer: CreateHostname, GetHostname, ListHostnames, UpdateHostname, DeleteHostname
# verifies(L2): oci/loadbalancer: CreatePathRouteSet, GetPathRouteSet, ListPathRouteSets, UpdatePathRouteSet, DeletePathRouteSet
# verifies(L2): oci/loadbalancer: CreateRuleSet, GetRuleSet, ListRuleSets, UpdateRuleSet, DeleteRuleSet
# verifies(L2): oci/loadbalancer: CreateCertificate, ListCertificates, DeleteCertificate
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.load_balancer.models


@pytest.fixture
def clients(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    kw = {"signer": signer, "service_endpoint": mcle}
    return oci.load_balancer.LoadBalancerClient(cfg, **kw), oci.core.VirtualNetworkClient(cfg, **kw)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def make_lb(lb, net, comp, name="web", **kw):
    vcn = net.create_vcn(oci.core.models.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16")).data
    subnet = net.create_subnet(oci.core.models.CreateSubnetDetails(
        compartment_id=comp, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data.id
    r = lb.create_load_balancer(M.CreateLoadBalancerDetails(
        compartment_id=comp, display_name=name, shape_name="100Mbps", subnet_ids=[subnet], **kw))
    wr = lb.get_work_request(r.headers["opc-work-request-id"]).data
    assert wr.lifecycle_state == "SUCCEEDED" and wr.type == "CreateLoadBalancer"
    return wr.load_balancer_id


def wr_of(resp, lb):
    return lb.get_work_request(resp.headers["opc-work-request-id"]).data


def test_load_balancer_and_catalogs(clients, comp):
    lb, net = clients
    sets = {"pool": M.BackendSetDetails(policy="ROUND_ROBIN", health_checker=M.HealthCheckerDetails(
        protocol="HTTP", port=80, url_path="/health"))}
    lid = make_lb(lb, net, comp, backend_sets=sets,
                  listeners={"http": M.ListenerDetails(default_backend_set_name="pool", port=80, protocol="HTTP")})
    got = lb.get_load_balancer(lid).data
    assert got.display_name == "web" and got.lifecycle_state == "ACTIVE" and got.shape_name == "100Mbps"
    assert got.ip_addresses[0].ip_address and got.backend_sets["pool"].health_checker.url_path == "/health"
    assert got.listeners["http"].port == 80
    assert lid in [x.id for x in lb.list_load_balancers(comp).data]

    r = lb.update_load_balancer(M.UpdateLoadBalancerDetails(display_name="web2"), lid)
    assert wr_of(r, lb).type == "UpdateLoadBalancer"
    assert lb.get_load_balancer(lid).data.display_name == "web2"

    assert "100Mbps" in [s.name for s in lb.list_shapes(comp).data]
    assert "ROUND_ROBIN" in [p.name for p in lb.list_policies(comp).data]
    assert "HTTP" in [p.name for p in lb.list_protocols(comp).data]
    assert {"CreateLoadBalancer", "UpdateLoadBalancer"} <= {w.type for w in lb.list_work_requests(lid).data}

    health = lb.get_load_balancer_health(lid).data
    assert health.status == "OK" and health.total_backend_set_count == 1
    assert lb.get_backend_set_health(lid, "pool").data.status == "OK"

    r = lb.delete_load_balancer(lid)
    assert wr_of(r, lb).type == "DeleteLoadBalancer"
    with pytest.raises(oci.exceptions.ServiceError) as e:
        lb.get_load_balancer(lid)
    assert e.value.status == 404


def test_backend_sets_backends_and_listeners(clients, comp):
    lb, net = clients
    lid = make_lb(lb, net, comp)
    r = lb.create_backend_set(M.CreateBackendSetDetails(
        name="app", policy="LEAST_CONNECTIONS",
        health_checker=M.HealthCheckerDetails(protocol="TCP", port=8080)), lid)
    assert wr_of(r, lb).type == "CreateBackendSet"
    with pytest.raises(oci.exceptions.ServiceError) as e:
        lb.create_backend_set(M.CreateBackendSetDetails(
            name="app", policy="ROUND_ROBIN", health_checker=M.HealthCheckerDetails(protocol="TCP", port=1)), lid)
    assert e.value.status == 409
    assert lb.get_backend_set(lid, "app").data.policy == "LEAST_CONNECTIONS"
    assert [s.name for s in lb.list_backend_sets(lid).data] == ["app"]

    lb.update_backend_set(M.UpdateBackendSetDetails(
        policy="IP_HASH", backends=[], health_checker=M.HealthCheckerDetails(protocol="HTTP", port=8080, url_path="/up")),
        lid, "app")
    got = lb.get_backend_set(lid, "app").data
    assert got.policy == "IP_HASH" and got.health_checker.url_path == "/up"

    lb.create_backend(M.CreateBackendDetails(ip_address="10.0.1.10", port=8080, weight=2), lid, "app")
    lb.create_backend(M.CreateBackendDetails(ip_address="10.0.1.11", port=8080), lid, "app")
    assert sorted(b.name for b in lb.list_backends(lid, "app").data) == ["10.0.1.10:8080", "10.0.1.11:8080"]
    assert lb.get_backend(lid, "app", "10.0.1.10:8080").data.weight == 2
    assert lb.get_backend_set_health(lid, "app").data.total_backend_count == 2
    with pytest.raises(oci.exceptions.ServiceError) as e:
        lb.create_backend(M.CreateBackendDetails(ip_address="10.0.1.10", port=8080), lid, "app")
    assert e.value.status == 409
    lb.update_backend(M.UpdateBackendDetails(weight=5, backup=False, drain=True, offline=False),
                      lid, "app", "10.0.1.10:8080")
    got = lb.get_backend(lid, "app", "10.0.1.10:8080").data
    assert got.weight == 5 and got.drain
    lb.delete_backend(lid, "app", "10.0.1.11:8080")
    assert [b.name for b in lb.list_backends(lid, "app").data] == ["10.0.1.10:8080"]

    lb.create_listener(M.CreateListenerDetails(name="http", default_backend_set_name="app", port=80, protocol="HTTP"), lid)
    assert lb.get_load_balancer(lid).data.listeners["http"].port == 80
    lb.update_listener(M.UpdateListenerDetails(default_backend_set_name="app", port=8081, protocol="HTTP"), lid, "http")
    assert lb.get_load_balancer(lid).data.listeners["http"].port == 8081
    with pytest.raises(oci.exceptions.ServiceError) as e:
        lb.delete_backend_set(lid, "app")
    assert e.value.status == 409
    lb.delete_listener(lid, "http")
    assert "http" not in lb.get_load_balancer(lid).data.listeners
    lb.delete_backend_set(lid, "app")
    assert lb.list_backend_sets(lid).data == []
    with pytest.raises(oci.exceptions.ServiceError) as e:
        lb.get_backend_set(lid, "app")
    assert e.value.status == 404


def test_hostnames_route_sets_rules_and_certificates(clients, comp):
    lb, net = clients
    lid = make_lb(lb, net, comp)

    lb.create_hostname(M.CreateHostnameDetails(name="site", hostname="www.example.com"), lid)
    assert lb.get_hostname(lid, "site").data.hostname == "www.example.com"
    lb.update_hostname(M.UpdateHostnameDetails(hostname="app.example.com"), lid, "site")
    assert [h.hostname for h in lb.list_hostnames(lid).data] == ["app.example.com"]

    lb.create_backend_set(M.CreateBackendSetDetails(
        name="app", policy="ROUND_ROBIN", health_checker=M.HealthCheckerDetails(protocol="TCP", port=80)), lid)
    routes = [M.PathRoute(path="/api", path_match_type=M.PathMatchType(match_type="PREFIX_MATCH"),
                          backend_set_name="app")]
    lb.create_path_route_set(M.CreatePathRouteSetDetails(name="routes", path_routes=routes), lid)
    assert lb.get_path_route_set(lid, "routes").data.path_routes[0].path == "/api"
    lb.update_path_route_set(M.UpdatePathRouteSetDetails(path_routes=[M.PathRoute(
        path="/v2", path_match_type=M.PathMatchType(match_type="EXACT_MATCH"), backend_set_name="app")]), lid, "routes")
    assert [p.path_routes[0].path for p in lb.list_path_route_sets(lid).data] == ["/v2"]

    rule = M.AddHttpRequestHeaderRule(action="ADD_HTTP_REQUEST_HEADER", header="X-Env", value="test")
    lb.create_rule_set(lid, M.CreateRuleSetDetails(name="headers", items=[rule]))
    assert lb.get_rule_set(lid, "headers").data.items[0].header == "X-Env"
    lb.update_rule_set(lid, "headers", M.UpdateRuleSetDetails(items=[M.AddHttpRequestHeaderRule(
        action="ADD_HTTP_REQUEST_HEADER", header="X-Env", value="prod")]))
    assert [r.items[0].value for r in lb.list_rule_sets(lid).data] == ["prod"]

    lb.create_certificate(M.CreateCertificateDetails(
        certificate_name="cert", public_certificate="-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----",
        private_key="-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----"), lid)
    certs = lb.list_certificates(lid).data
    assert [c.certificate_name for c in certs] == ["cert"]
    assert not getattr(certs[0], "private_key", None)

    lb.create_listener(M.CreateListenerDetails(
        name="web", default_backend_set_name="app", port=80, protocol="HTTP", hostname_names=["site"],
        path_route_set_name="routes", rule_set_names=["headers"]), lid)
    for delete, name in ((lb.delete_hostname, "site"), (lb.delete_path_route_set, "routes"),
                         (lb.delete_rule_set, "headers")):
        with pytest.raises(oci.exceptions.ServiceError) as e:
            delete(lid, name)
        assert e.value.status == 409
    lb.delete_listener(lid, "web")
    lb.delete_hostname(lid, "site")
    lb.delete_path_route_set(lid, "routes")
    lb.delete_rule_set(lid, "headers")
    lb.delete_certificate(lid, "cert")
    assert lb.list_hostnames(lid).data == [] and lb.list_path_route_sets(lid).data == []
    assert lb.list_rule_sets(lid).data == [] and lb.list_certificates(lid).data == []
