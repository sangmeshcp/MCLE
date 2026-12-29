# verifies(L2): azure/applicationgateway: ApplicationGateways_CreateOrUpdate, ApplicationGateways_Get, ApplicationGateways_UpdateTags, ApplicationGateways_Delete, ApplicationGateways_List, ApplicationGateways_ListAll
# verifies(L2): azure/applicationgateway: ApplicationGateways_Start, ApplicationGateways_Stop
# verifies(L2): azure/applicationgateway: WebApplicationFirewallPolicies_CreateOrUpdate, WebApplicationFirewallPolicies_Get, WebApplicationFirewallPolicies_Delete, WebApplicationFirewallPolicies_List, WebApplicationFirewallPolicies_ListAll
"""Application gateways and their firewall policies through the network management SDK."""
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.mgmt.network import NetworkManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient

from azure_iam import Enforced, holder, https  # noqa: F401
from test_azure_arm_resources import SUB, _Bearer, _UnusedCredential


def client(url):
    return NetworkManagementClient(_UnusedCredential(), SUB, base_url=url, authentication_policy=_Bearer())


def gateway(rg, name, vnet_id, listener_port="port80"):
    own = f"/subscriptions/{SUB}/resourceGroups/{rg}/providers/Microsoft.Network/applicationGateways/{name}"
    ref = lambda collection, child: {"id": f"{own}/{collection}/{child}"}
    child = lambda name, **properties: {"name": name, "properties": properties}
    return {"location": "eastus", "properties": {
        "sku": {"name": "Standard_v2", "tier": "Standard_v2", "capacity": 1},
        "gatewayIPConfigurations": [child("ip", subnet={"id": f"{vnet_id}/subnets/gw"})],
        "frontendIPConfigurations": [child("front", privateIPAddress="10.0.0.10")],
        "frontendPorts": [child("port80", port=80)],
        "backendAddressPools": [child("pool", backendAddresses=[{"ipAddress": "10.0.0.20"}])],
        "backendHttpSettingsCollection": [child("http", port=80, protocol="Http")],
        "httpListeners": [child("listener", protocol="Http",
                                frontendIPConfiguration=ref("frontendIPConfigurations", "front"),
                                frontendPort=ref("frontendPorts", listener_port))],
        "requestRoutingRules": [child("rule", ruleType="Basic", priority=100,
                                      httpListener=ref("httpListeners", "listener"),
                                      backendAddressPool=ref("backendAddressPools", "pool"),
                                      backendHttpSettings=ref("backendHttpSettingsCollection", "http"))],
    }}


def network(network_client, rg):
    return network_client.virtual_networks.begin_create_or_update(rg, "vnet", {
        "location": "eastus", "properties": {
            "addressSpace": {"addressPrefixes": ["10.0.0.0/16"]},
            "subnets": [{"name": "gw", "properties": {"addressPrefix": "10.0.0.0/24"}}]}}).result()


def test_gateway_lifecycle(mcle):
    c = client(mcle)
    rg = "agw-" + uuid.uuid4().hex[:8]
    ResourceManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer()
                             ).resource_groups.create_or_update(rg, {"location": "eastus"})
    vnet = network(c, rg)
    gateways = c.application_gateways
    made = gateways.begin_create_or_update(rg, "g", gateway(rg, "g", vnet.id)).result()
    assert made.provisioning_state == "Succeeded" and made.operational_state == "Running"
    assert made.frontend_ports[0].id == f"{made.id}/frontendPorts/port80"
    assert made.http_listeners[0].frontend_port.id == made.frontend_ports[0].id

    with pytest.raises(HttpResponseError) as e:
        gateways.begin_create_or_update(rg, "bad", gateway(rg, "bad", vnet.id, "missing")).result()
    assert e.value.error.code == "InvalidResourceReference"
    with pytest.raises(HttpResponseError) as e:
        gateways.begin_create_or_update(rg, "bad", gateway(rg, "bad", vnet.id + "x")).result()
    assert e.value.error.code == "InvalidResourceReference"

    gateways.begin_stop(rg, "g").result()
    assert gateways.get(rg, "g").operational_state == "Stopped"
    gateways.update_tags(rg, "g", {"tags": {"env": "dev"}})
    assert gateways.begin_create_or_update(rg, "g", gateway(rg, "g", vnet.id)).result().operational_state == "Stopped"
    gateways.begin_start(rg, "g").result()
    assert gateways.get(rg, "g").operational_state == "Running"
    assert [g.name for g in gateways.list(rg)] == ["g"]
    assert "g" in [g.name for g in gateways.list_all()]
    gateways.begin_delete(rg, "g").result()
    with pytest.raises(ResourceNotFoundError):
        gateways.get(rg, "g")


def test_firewall_policy(mcle):
    c = client(mcle)
    rg = "waf-" + uuid.uuid4().hex[:8]
    policies = c.web_application_firewall_policies
    policies.create_or_update(rg, "p", {"location": "eastus", "properties": {"managedRules": {
        "managedRuleSets": [{"ruleSetType": "OWASP", "ruleSetVersion": "3.2"}]}}})
    assert policies.get(rg, "p").managed_rules.managed_rule_sets[0].rule_set_type == "OWASP"
    assert [p.name for p in policies.list(rg)] == ["p"]
    assert "p" in [p.name for p in policies.list_all()]
    policies.begin_delete(rg, "p").result()
    assert list(policies.list(rg)) == []


def test_allow_and_deny(https, monkeypatch):
    admin = holder(https, monkeypatch, "Contributor", NetworkManagementClient)
    reader = holder(https, monkeypatch, "Reader", NetworkManagementClient)
    with Enforced(https[0]):
        vnet = network(admin, "scoped")
        admin.application_gateways.begin_create_or_update("scoped", "g", gateway("scoped", "g", vnet.id)).result()
        assert reader.application_gateways.get("scoped", "g").name == "g"
        for call in [lambda: reader.application_gateways.begin_stop("scoped", "g"),
                     lambda: reader.application_gateways.begin_delete("scoped", "g")]:
            with pytest.raises(HttpResponseError) as e:
                call().result()
            assert e.value.status_code == 403
        admin.application_gateways.begin_delete("scoped", "g").result()
