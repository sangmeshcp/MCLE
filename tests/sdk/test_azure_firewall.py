# verifies(L2): azure/firewall: AzureFirewalls_CreateOrUpdate, AzureFirewalls_Get, AzureFirewalls_UpdateTags, AzureFirewalls_Delete, AzureFirewalls_List, AzureFirewalls_ListAll
# verifies(L2): azure/firewall: FirewallPolicies_CreateOrUpdate, FirewallPolicies_Get, FirewallPolicies_UpdateTags, FirewallPolicies_Delete, FirewallPolicies_List, FirewallPolicies_ListAll
# verifies(L2): azure/firewall: FirewallPolicyRuleCollectionGroups_CreateOrUpdate, FirewallPolicyRuleCollectionGroups_Get, FirewallPolicyRuleCollectionGroups_Delete, FirewallPolicyRuleCollectionGroups_List
"""Azure Firewall, policies and rule collection groups through the network SDK."""
import pytest
from azure.core.exceptions import ResourceNotFoundError

from test_azure_compute import PROVIDERS, clients, refused  # noqa: F401


def policy(**properties):
    return {"location": "eastus", "properties": properties}


def rules(priority=200, kind="FirewallPolicyFilterRuleCollection", action="Allow", items=None):
    items = items or [{"ruleType": "NetworkRule", "name": "dns", "ipProtocols": ["UDP"],
                       "sourceAddresses": ["10.0.0.0/24"], "destinationAddresses": ["1.1.1.1"],
                       "destinationPorts": ["53"]}]
    return {"properties": {"priority": priority, "ruleCollections": [
        {"ruleCollectionType": kind, "name": "base", "priority": 300, "action": {"type": action}, "rules": items}]}}


def firewall_body(group, **properties):
    base = PROVIDERS.format(group) + "/Microsoft.Network"
    return {"location": "eastus", "properties": {"ipConfigurations": [{"name": "ip", "properties": {
        "subnet": {"id": f"{base}/virtualNetworks/hub/subnets/AzureFirewallSubnet"},
        "publicIPAddress": {"id": f"{base}/publicIPAddresses/egress"}}}], **properties}}


def prerequisites(network, group):
    network.virtual_networks.begin_create_or_update(group, "hub", {"location": "eastus", "properties": {
        "addressSpace": {"addressPrefixes": ["10.0.0.0/16"]},
        "subnets": [{"name": "AzureFirewallSubnet", "properties": {"addressPrefix": "10.0.1.0/26"}},
                    {"name": "app", "properties": {"addressPrefix": "10.0.2.0/24"}}]}}).result()
    network.public_ip_addresses.begin_create_or_update(group, "egress", {
        "location": "eastus", "sku": {"name": "Standard"},
        "properties": {"publicIPAllocationMethod": "Static"}}).result()


def test_policies_and_rule_collection_groups(clients):
    group, _, network = clients
    policies, groups = network.firewall_policies, network.firewall_policy_rule_collection_groups
    parent = policies.begin_create_or_update(group, "parent", policy()).result()
    assert parent.sku.tier == "Standard" and parent.threat_intel_mode == "Alert" and parent.etag
    child = policies.begin_create_or_update(group, "child", policy(basePolicy={"id": parent.id})).result()
    assert [c.id for c in policies.get(group, "parent").child_policies] == [child.id]
    assert sorted(p.name for p in policies.list(group)) == ["child", "parent"]
    assert "child" in [p.name for p in policies.list_all()]
    assert policies.update_tags(group, "parent", {"tags": {"env": "dev"}}).tags == {"env": "dev"}

    made = groups.begin_create_or_update(group, "parent", "base", rules()).result()
    assert made.provisioning_state == "Succeeded" and made.rule_collections[0].rules[0].name == "dns"
    assert [g.id for g in policies.get(group, "parent").rule_collection_groups] == [made.id]
    assert groups.get(group, "parent", "base").priority == 200
    assert [g.name for g in groups.list(group, "parent")] == ["base"]

    def put(name, body):
        return lambda: groups.begin_create_or_update(group, "parent", name, body).result()

    refused(put("other", rules()), "FirewallPolicyRuleCollectionGroupPriorityInUse")
    refused(put("other", rules(priority=99)), "FirewallPolicyRuleCollectionPriorityInvalid")
    refused(put("other", rules(priority=400, action="Dnat")), "InvalidRequestFormat")
    nat = [{"ruleType": "NatRule", "name": "in", "ipProtocols": ["TCP"], "sourceAddresses": ["*"],
            "destinationAddresses": ["20.0.0.1"], "destinationPorts": ["80"]}]
    refused(put("other", rules(400, "FirewallPolicyNatRuleCollection", "Dnat", nat)), "InvalidRequestFormat")
    nat[0].update(translatedAddress="10.0.2.4", translatedPort="8080")
    put("other", rules(400, "FirewallPolicyNatRuleCollection", "Dnat", nat))()
    web = {"ruleType": "ApplicationRule", "name": "web", "sourceAddresses": ["*"], "targetFqdns": ["example.com"]}
    refused(put("third", rules(500, items=[web])), "InvalidRequestFormat")
    web["protocols"] = [{"protocolType": "Https", "port": 443}]
    put("third", rules(500, items=[web]))()
    mixed = rules()["properties"]["ruleCollections"][0]["rules"] + [web]
    refused(put("fourth", rules(600, items=mixed)), "InvalidRequestFormat")

    refused(lambda: policies.begin_delete(group, "parent").result(), "InUseResourceCannotBeDeleted")
    refused(lambda: policies.begin_create_or_update(group, "parent", policy(basePolicy={"id": child.id})).result(),
            "InvalidRequestFormat")
    groups.begin_delete(group, "parent", "third").result()
    policies.begin_delete(group, "child").result()
    policies.begin_delete(group, "parent").result()
    policies.begin_delete(group, "parent").result()
    with pytest.raises(ResourceNotFoundError):
        groups.get(group, "parent", "base")


def test_firewall(clients):
    group, _, network = clients
    prerequisites(network, group)
    firewalls, policies = network.azure_firewalls, network.firewall_policies
    strict = policies.begin_create_or_update(group, "p", policy(sku={"tier": "Premium"})).result()

    def put(name, body):
        return lambda: firewalls.begin_create_or_update(group, name, body).result()

    refused(put("fw", firewall_body(group, firewallPolicy={"id": strict.id})), "InvalidRequestFormat")
    body = firewall_body(group, sku={"name": "AZFW_VNet", "tier": "Premium"}, firewallPolicy={"id": strict.id})
    made = put("fw", body)()
    assert made.provisioning_state == "Succeeded" and made.threat_intel_mode == "Alert"
    assert made.ip_configurations[0].private_ip_address == "10.0.1.4"
    assert made.ip_configurations[0].id.endswith("/azureFirewalls/fw/ipConfigurations/ip")
    assert [f.id for f in policies.get(group, "p").firewalls] == [made.id]
    refused(lambda: policies.begin_delete(group, "p").result(), "InUseResourceCannotBeDeleted")
    refused(put("second", firewall_body(group)), "PublicIPAddressInUse")
    wrong = firewall_body(group)
    wrong["properties"]["ipConfigurations"][0]["properties"]["subnet"]["id"] = \
        wrong["properties"]["ipConfigurations"][0]["properties"]["subnet"]["id"].replace("AzureFirewallSubnet", "app")
    refused(put("third", wrong), "AzureFirewallSubnetNameInvalid")
    assert firewalls.begin_update_tags(group, "fw", {"tags": {"env": "dev"}}).result().tags == {"env": "dev"}
    assert firewalls.get(group, "fw").firewall_policy.id == strict.id
    assert [f.name for f in firewalls.list(group)] == ["fw"]
    assert "fw" in [f.name for f in firewalls.list_all()]
    firewalls.begin_delete(group, "fw").result()
    with pytest.raises(ResourceNotFoundError):
        firewalls.get(group, "fw")
    policies.begin_delete(group, "p").result()
