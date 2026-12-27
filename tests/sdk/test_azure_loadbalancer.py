# verifies(L2): azure/loadbalancer: LoadBalancers_CreateOrUpdate, LoadBalancers_Get, LoadBalancers_UpdateTags, LoadBalancers_List, LoadBalancers_ListAll, LoadBalancers_Delete, LoadBalancerNetworkInterfaces_List
# verifies(L2): azure/loadbalancer: LoadBalancerBackendAddressPools_CreateOrUpdate, LoadBalancerBackendAddressPools_Get, LoadBalancerBackendAddressPools_List, LoadBalancerBackendAddressPools_Delete
# verifies(L2): azure/loadbalancer: InboundNatRules_CreateOrUpdate, InboundNatRules_Get, InboundNatRules_List, InboundNatRules_Delete
# verifies(L2): azure/loadbalancer: LoadBalancerFrontendIPConfigurations_Get, LoadBalancerFrontendIPConfigurations_List, LoadBalancerLoadBalancingRules_Get, LoadBalancerLoadBalancingRules_List
# verifies(L2): azure/loadbalancer: LoadBalancerOutboundRules_Get, LoadBalancerOutboundRules_List, LoadBalancerProbes_Get, LoadBalancerProbes_List
"""Load balancers through the Network SDK: children that agree with their parent, references,
back references on public IPs and network interfaces, conflicts and access checks."""
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.mgmt.network import NetworkManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient

from azure_iam import Enforced, holder, https  # noqa: F401
from test_azure_arm_resources import SUB, _Bearer, _UnusedCredential


@pytest.fixture
def clients(mcle):
    def make(cls):
        return cls(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())

    group = f"rg-lb-{uuid.uuid4().hex[:8]}"
    make(ResourceManagementClient).resource_groups.create_or_update(group, {"location": "eastus"})
    return group, make(NetworkManagementClient)


def child(group, lb, collection, name):
    return (f"/subscriptions/{SUB}/resourceGroups/{group}/providers/Microsoft.Network/loadBalancers/{lb}"
            f"/{collection}/{name}")


def refused(call, code):
    with pytest.raises(HttpResponseError) as e:
        call()
    assert e.value.error.code == code, e.value.error
    return e.value


def public_ip(network, group, name, sku="Standard"):
    return network.public_ip_addresses.begin_create_or_update(group, name, {
        "location": "eastus", "sku": {"name": sku}, "properties": {"publicIPAllocationMethod": "Static"}}).result()


def body(group, lb, ip, **more):
    def ref(collection, name):
        return {"id": child(group, lb, collection, name)}

    properties = {
        "frontendIPConfigurations": [{"name": "fe", "properties": {"publicIPAddress": {"id": ip}}}],
        "backendAddressPools": [{"name": "pool"}],
        "probes": [{"name": "hp", "properties": {"protocol": "Http", "port": 80, "requestPath": "/"}}],
        "loadBalancingRules": [{"name": "http", "properties": {
            "protocol": "Tcp", "frontendPort": 80, "backendPort": 80,
            "frontendIPConfiguration": ref("frontendIPConfigurations", "fe"),
            "backendAddressPool": ref("backendAddressPools", "pool"), "probe": ref("probes", "hp")}}],
        "inboundNatRules": [{"name": "ssh", "properties": {
            "protocol": "Tcp", "frontendPort": 50022, "backendPort": 22,
            "frontendIPConfiguration": ref("frontendIPConfigurations", "fe")}}],
        "outboundRules": [{"name": "out", "properties": {
            "protocol": "All", "frontendIPConfigurations": [ref("frontendIPConfigurations", "fe")],
            "backendAddressPool": ref("backendAddressPools", "pool")}}],
        **more,
    }
    return {"location": "eastus", "sku": {"name": "Standard"}, "properties": properties}


def test_children_and_references(clients):
    group, network = clients
    lbs = network.load_balancers
    ip = public_ip(network, group, "pip")
    made = lbs.begin_create_or_update(group, "lb", body(group, "lb", ip.id)).result()
    assert made.provisioning_state == "Succeeded" and made.sku.name == "Standard"
    frontend = network.load_balancer_frontend_ip_configurations.get(group, "lb", "fe")
    assert frontend.id == child(group, "lb", "frontendIPConfigurations", "fe")
    assert [r.id for r in frontend.load_balancing_rules] == [child(group, "lb", "loadBalancingRules", "http")]
    assert [r.id for r in frontend.inbound_nat_rules] == [child(group, "lb", "inboundNatRules", "ssh")]
    assert network.public_ip_addresses.get(group, "pip").ip_configuration.id == frontend.id
    probe = network.load_balancer_probes.get(group, "lb", "hp")
    assert probe.interval_in_seconds == 15 and len(probe.load_balancing_rules) == 1
    rule = network.load_balancer_load_balancing_rules.get(group, "lb", "http")
    assert rule.idle_timeout_in_minutes == 4 and rule.load_distribution == "Default"
    assert network.load_balancer_outbound_rules.get(group, "lb", "out").protocol == "All"
    for operations, name in [(network.load_balancer_frontend_ip_configurations, "fe"),
                             (network.load_balancer_probes, "hp"),
                             (network.load_balancer_load_balancing_rules, "http"),
                             (network.load_balancer_outbound_rules, "out"),
                             (network.load_balancer_backend_address_pools, "pool"),
                             (network.inbound_nat_rules, "ssh")]:
        assert [c.name for c in operations.list(group, "lb")] == [name]
    with pytest.raises(ResourceNotFoundError):
        network.load_balancer_probes.get(group, "lb", "nope")
    assert [lb.name for lb in lbs.list(group)] == ["lb"]
    assert "lb" in [lb.name for lb in lbs.list_all()]
    assert lbs.update_tags(group, "lb", {"tags": {"env": "dev"}}).tags == {"env": "dev"}
    # A body read and written back is accepted and changes nothing but the entity tag.
    read = lbs.get(group, "lb")
    again = lbs.begin_create_or_update(group, "lb", read).result()
    assert again.etag != read.etag and len(again.load_balancing_rules) == 1

    broken = body(group, "lb", ip.id)
    broken["properties"]["probes"] = []
    refused(lambda: lbs.begin_create_or_update(group, "lb", broken).result(), "InvalidResourceReference")
    refused(lambda: network.load_balancer_backend_address_pools.begin_delete(group, "lb", "pool").result(),
            "InvalidResourceReference")
    refused(lambda: lbs.begin_create_or_update(group, "lb", body(group, "lb", ip.id + "-gone")).result(),
            "InvalidResourceReference")
    refused(lambda: lbs.begin_create_or_update(
        group, "other", body(group, "other", ip.id)).result(), "PublicIPAddressInUse")
    refused(lambda: lbs.begin_create_or_update(
        group, "other", body(group, "other", public_ip(network, group, "basic", "Basic").id)).result(),
        "PublicIPAndLBSkuDontMatch")
    clash = body(group, "lb", ip.id)
    clash["properties"]["inboundNatRules"][0]["properties"]["frontendPort"] = 80
    refused(lambda: lbs.begin_create_or_update(group, "lb", clash).result(),
            "RulesUseSameFrontendPortAndProtocol")
    bad = body(group, "lb", ip.id)
    del bad["properties"]["probes"][0]["properties"]["requestPath"]
    refused(lambda: lbs.begin_create_or_update(group, "lb", bad).result(), "InvalidParameter")
    refused(lambda: network.public_ip_addresses.begin_delete(group, "pip").result(),
            "PublicIPAddressCannotBeDeleted")

    lbs.begin_delete(group, "lb").result()
    with pytest.raises(ResourceNotFoundError):
        lbs.get(group, "lb")
    assert network.public_ip_addresses.get(group, "pip").ip_configuration is None
    network.public_ip_addresses.begin_delete(group, "pip").result()


def test_pools_nat_rules_and_interfaces(clients):
    group, network = clients
    lbs, pools, nat = (network.load_balancers, network.load_balancer_backend_address_pools,
                       network.inbound_nat_rules)
    ip = public_ip(network, group, "pip")
    made = lbs.begin_create_or_update(group, "lb", body(group, "lb", ip.id)).result()
    second = pools.begin_create_or_update(group, "lb", "second", {"name": "second"}).result()
    assert second.provisioning_state == "Succeeded"
    assert sorted(p.name for p in lbs.get(group, "lb").backend_address_pools) == ["pool", "second"]
    rule = nat.begin_create_or_update(group, "lb", "rdp", {"properties": {
        "protocol": "Tcp", "frontendPort": 50389, "backendPort": 3389,
        "frontendIPConfiguration": {"id": child(group, "lb", "frontendIPConfigurations", "fe")}}}).result()
    assert rule.idle_timeout_in_minutes == 4
    assert nat.get(group, "lb", "rdp").frontend_port == 50389
    refused(lambda: nat.begin_create_or_update(group, "lb", "bad", {"properties": {
        "protocol": "Tcp", "frontendPort": 50389, "backendPort": 1,
        "frontendIPConfiguration": {"id": child(group, "lb", "frontendIPConfigurations", "fe")}}}).result(),
        "RulesUseSameFrontendPortAndProtocol")

    def nic(name, pool):
        return network.network_interfaces.begin_create_or_update(group, name, {
            "location": "eastus", "properties": {"ipConfigurations": [{"name": "internal", "properties": {
                "loadBalancerBackendAddressPools": [{"id": child(group, "lb", "backendAddressPools", pool)}],
                "loadBalancerInboundNatRules": [{"id": child(group, "lb", "inboundNatRules", "rdp")}]}}]}}).result()

    refused(lambda: nic("nic", "nope"), "InvalidResourceReference")
    interface = nic("nic", "second")
    member = f"{interface.id}/ipConfigurations/internal"
    assert [c.id for c in pools.get(group, "lb", "second").backend_ip_configurations] == [member]
    assert nat.get(group, "lb", "rdp").backend_ip_configuration.id == member
    assert [n.name for n in network.load_balancer_network_interfaces.list(group, "lb")] == ["nic"]

    pools.begin_delete(group, "lb", "second").result()
    nat.begin_delete(group, "lb", "rdp").result()
    config = network.network_interfaces.get(group, "nic").ip_configurations[0]
    assert not config.load_balancer_backend_address_pools and not config.load_balancer_inbound_nat_rules
    with pytest.raises(ResourceNotFoundError):
        pools.get(group, "lb", "second")

    read = lbs.get(group, "lb")
    lbs.begin_create_or_update(group, "lb", read, headers={"If-Match": read.etag}).result()
    with pytest.raises(HttpResponseError) as e:
        lbs.begin_create_or_update(group, "lb", made, headers={"If-Match": made.etag}).result()
    assert e.value.status_code == 412


def test_access(https, monkeypatch):
    admin = holder(https, monkeypatch, "Contributor", NetworkManagementClient)
    reader = holder(https, monkeypatch, "Reader", NetworkManagementClient)
    name = f"lb-{uuid.uuid4().hex[:6]}"
    with Enforced(https[0]):
        admin.load_balancers.begin_create_or_update("scoped", name, {
            "location": "eastus", "properties": {"backendAddressPools": [{"name": "pool"}]}}).result()
        assert reader.load_balancers.get("scoped", name).name == name
        assert [p.name for p in reader.load_balancer_backend_address_pools.list("scoped", name)] == ["pool"]
        for call in [lambda: reader.load_balancers.begin_delete("scoped", name),
                     lambda: reader.load_balancer_backend_address_pools.begin_create_or_update(
                         "scoped", name, "more", {"name": "more"})]:
            refused(lambda: call().result(), "AuthorizationFailed")
        admin.load_balancers.begin_delete("scoped", name).result()
