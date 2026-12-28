# verifies(L2): oci/loadbalancer: CreateRoutingPolicy, GetRoutingPolicy, ListRoutingPolicies, UpdateRoutingPolicy, DeleteRoutingPolicy
# verifies(L2): oci/loadbalancer: CreateSSLCipherSuite, GetSSLCipherSuite, ListSSLCipherSuites, UpdateSSLCipherSuite, DeleteSSLCipherSuite
# verifies(L2): oci/loadbalancer: GetBackendHealth, GetHealthChecker, UpdateHealthChecker, ListListenerRules, ListLoadBalancerHealths
# verifies(L2): oci/loadbalancer: GetIcmpConfig, UpdateIcmpConfig, UpdateLoadBalancerShape, UpdateNetworkSecurityGroups, ChangeLoadBalancerCompartment
import oci
import pytest

from test_oci_iam_compartments import Tenant, enforce

M = oci.load_balancer.models
COMP = "ocid1.compartment.oc1..c"
OTHER = "ocid1.compartment.oc1..d"


def status(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status


def test_load_balancer_extras(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    kw = {"signer": t.admin, "service_endpoint": mcle}
    net = oci.core.VirtualNetworkClient(t.cfg, **kw)
    lbc = oci.load_balancer.LoadBalancerClient(t.cfg, **kw)
    V = oci.core.models
    vcn = net.create_vcn(V.CreateVcnDetails(compartment_id=COMP, cidr_block="10.0.0.0/16")).data
    subnet = net.create_subnet(V.CreateSubnetDetails(compartment_id=COMP, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data
    wr = lbc.create_load_balancer(M.CreateLoadBalancerDetails(
        compartment_id=COMP, display_name="lb", shape_name="100Mbps", subnet_ids=[subnet.id],
        backend_sets={"web": M.BackendSetDetails(
            policy="ROUND_ROBIN", health_checker=M.HealthCheckerDetails(protocol="HTTP"),
            backends=[M.BackendDetails(ip_address="10.0.1.5", port=80)])})).headers["opc-work-request-id"]
    lb = lbc.get_work_request(wr).data.load_balancer_id

    assert lbc.get_backend_health(lb, "web", "10.0.1.5:80").data.status == "OK"
    assert status(lbc.get_backend_health, lb, "web", "10.0.1.9:80") == 404
    lbc.update_health_checker(M.UpdateHealthCheckerDetails(
        protocol="TCP", port=8080, retries=3, return_code=200, timeout_in_millis=1000,
        interval_in_millis=5000, response_body_regex=""), lb, "web")
    assert lbc.get_health_checker(lb, "web").data.port == 8080
    assert [h.load_balancer_id for h in lbc.list_load_balancer_healths(COMP).data] == [lb]

    lbc.create_rule_set(lb, M.CreateRuleSetDetails(name="hdr", items=[M.AddHttpRequestHeaderRule(header="a", value="b")]))
    lbc.create_routing_policy(M.CreateRoutingPolicyDetails(
        name="rp", condition_language_version="V1", rules=[M.RoutingRule(
            name="r", condition="all(http.request.url.path eq '/a')",
            actions=[M.ForwardToBackendSet(backend_set_name="web")])]), lb)
    assert lbc.get_routing_policy(lb, "rp").data.rules[0].name == "r"
    lbc.update_routing_policy(M.UpdateRoutingPolicyDetails(condition_language_version="V1", rules=[]), lb, "rp")
    assert [p.name for p in lbc.list_routing_policies(lb).data] == ["rp"]
    lbc.create_ssl_cipher_suite(M.CreateSSLCipherSuiteDetails(name="suite", ciphers=["ECDHE-RSA-AES128-GCM-SHA256"]), lb)
    lbc.update_ssl_cipher_suite(M.UpdateSSLCipherSuiteDetails(ciphers=["AES128-SHA"]), lb, "suite")
    assert lbc.get_ssl_cipher_suite(lb, "suite").data.ciphers == ["AES128-SHA"]
    assert [s.name for s in lbc.list_ssl_cipher_suites(lb).data] == ["suite"]
    lbc.create_listener(M.CreateListenerDetails(
        name="in", default_backend_set_name="web", port=80, protocol="HTTP", rule_set_names=["hdr"],
        routing_policy_name="rp"), lb)
    assert lbc.list_listener_rules(lb, "in").data[0].rule_set_name == "hdr"
    assert status(lbc.delete_routing_policy, lb, "rp") == 409
    lbc.delete_listener(lb, "in")
    lbc.delete_routing_policy(lb, "rp")
    lbc.delete_ssl_cipher_suite(lb, "suite")
    assert status(lbc.get_ssl_cipher_suite, lb, "suite") == 404

    lbc.update_load_balancer_shape(lb, M.UpdateLoadBalancerShapeDetails(
        shape_name="flexible", shape_details=M.ShapeDetails(minimum_bandwidth_in_mbps=10, maximum_bandwidth_in_mbps=20)))
    lbc.update_network_security_groups(M.UpdateNetworkSecurityGroupsDetails(network_security_group_ids=["n"]), lb)
    got = lbc.get_load_balancer(lb).data
    assert got.shape_name == "flexible" and got.network_security_group_ids == ["n"]

    # Older SDKs have no icmpConfig calls.
    if hasattr(lbc, "get_icmp_config"):
        assert lbc.get_icmp_config(lb).data.icmp_response_based_on == "VIP"
        lbc.update_icmp_config(lb, M.UpdateIcmpConfigDetails(icmp_backend_set_names=["web"]))
        assert lbc.get_icmp_config(lb).data.icmp_backend_set_names == ["web"]
        assert status(lbc.update_icmp_config, lb, M.UpdateIcmpConfigDetails(icmp_backend_set_names=["no"])) == 404

    viewer = oci.load_balancer.LoadBalancerClient(
        t.cfg, signer=t.principal("lbview", "Allow group {group} to read load-balancers in tenancy")[1],
        service_endpoint=mcle)
    enforce(mcle)
    try:
        assert viewer.get_load_balancer(lb).data.id == lb
        assert status(viewer.update_network_security_groups,
                      M.UpdateNetworkSecurityGroupsDetails(network_security_group_ids=[]), lb) == 404
    finally:
        enforce(mcle, "audit")
    lbc.change_load_balancer_compartment(lb, M.ChangeLoadBalancerCompartmentDetails(compartment_id=OTHER))
    assert lbc.get_load_balancer(lb).data.compartment_id == OTHER
