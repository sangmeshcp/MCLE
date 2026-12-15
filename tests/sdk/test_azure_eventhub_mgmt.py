# verifies(L2): azure/eventhub: Namespaces_CreateOrUpdate, Namespaces_Get, Namespaces_Update, Namespaces_Delete, Namespaces_List, Namespaces_ListByResourceGroup
# verifies(L2): azure/eventhub: Namespaces_GetNetworkRuleSet, Namespaces_CreateOrUpdateNetworkRuleSet, Namespaces_ListNetworkRuleSet
# verifies(L2): azure/eventhub: Namespaces_GetAuthorizationRule, Namespaces_CreateOrUpdateAuthorizationRule, Namespaces_DeleteAuthorizationRule, Namespaces_ListAuthorizationRules, Namespaces_ListKeys
# verifies(L2): azure/eventhub: EventHubs_CreateOrUpdate, EventHubs_Get, EventHubs_Delete, EventHubs_ListByNamespace
# verifies(L2): azure/eventhub: EventHubs_GetAuthorizationRule, EventHubs_CreateOrUpdateAuthorizationRule, EventHubs_DeleteAuthorizationRule, EventHubs_ListAuthorizationRules, EventHubs_ListKeys
# verifies(L2): azure/eventhub: ConsumerGroups_CreateOrUpdate, ConsumerGroups_Get, ConsumerGroups_Delete, ConsumerGroups_ListByEventHub
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.eventhub import EventHubManagementClient
from azure.mgmt.eventhub.models import AuthorizationRule, ConsumerGroup, EHNamespace, Eventhub, NetworkRuleSet
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-eh"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def eh(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    return EventHubManagementClient(_UnusedCredential(), SUB, **kw)


def test_namespaces(eh):
    ns = eh.namespaces.begin_create_or_update(RG, "ns1", EHNamespace(location="eastus", tags={"env": "t"})).result()
    assert ns.name == "ns1" and ns.provisioning_state == "Succeeded"
    assert ns.service_bus_endpoint.startswith("https://ns1.")
    assert eh.namespaces.get(RG, "ns1").tags == {"env": "t"}
    assert eh.namespaces.update(RG, "ns1", EHNamespace(tags={"env": "u"})).tags == {"env": "u"}
    assert [n.name for n in eh.namespaces.list_by_resource_group(RG)] == ["ns1"]
    assert "ns1" in [n.name for n in eh.namespaces.list()]

    rules = eh.namespaces.list_authorization_rules(RG, "ns1")
    assert "RootManageSharedAccessKey" in [r.name for r in rules]
    rule = eh.namespaces.create_or_update_authorization_rule(RG, "ns1", "send", AuthorizationRule(rights=["Send"]))
    assert rule.rights == ["Send"]
    assert eh.namespaces.get_authorization_rule(RG, "ns1", "send").name == "send"
    keys = eh.namespaces.list_keys(RG, "ns1", "send")
    assert keys.primary_key and keys.primary_connection_string
    eh.namespaces.delete_authorization_rule(RG, "ns1", "send")
    with pytest.raises(ResourceNotFoundError):
        eh.namespaces.get_authorization_rule(RG, "ns1", "send")

    nrs = eh.namespaces.get_network_rule_set(RG, "ns1")
    assert nrs.default_action == "Allow"
    nrs = eh.namespaces.create_or_update_network_rule_set(RG, "ns1", NetworkRuleSet(default_action="Deny"))
    assert nrs.default_action == "Deny"
    assert [n.default_action for n in eh.namespaces.list_network_rule_set(RG, "ns1").value] == ["Deny"]

    eh.namespaces.begin_delete(RG, "ns1").result()
    with pytest.raises(ResourceNotFoundError):
        eh.namespaces.get(RG, "ns1")


def test_event_hubs(eh):
    eh.namespaces.begin_create_or_update(RG, "ns2", EHNamespace(location="eastus")).result()
    hub = eh.event_hubs.create_or_update(RG, "ns2", "orders", Eventhub(partition_count=2, message_retention_in_days=3))
    assert hub.name == "orders" and hub.partition_count == 2 and hub.partition_ids == ["0", "1"]
    assert eh.event_hubs.get(RG, "ns2", "orders").message_retention_in_days == 3
    assert [h.name for h in eh.event_hubs.list_by_namespace(RG, "ns2")] == ["orders"]

    eh.event_hubs.create_or_update_authorization_rule(RG, "ns2", "orders", "listen", AuthorizationRule(rights=["Listen"]))
    assert eh.event_hubs.get_authorization_rule(RG, "ns2", "orders", "listen").rights == ["Listen"]
    assert "listen" in [r.name for r in eh.event_hubs.list_authorization_rules(RG, "ns2", "orders")]
    assert eh.event_hubs.list_keys(RG, "ns2", "orders", "listen").primary_key
    eh.event_hubs.delete_authorization_rule(RG, "ns2", "orders", "listen")
    with pytest.raises(ResourceNotFoundError):
        eh.event_hubs.get_authorization_rule(RG, "ns2", "orders", "listen")

    eh.event_hubs.delete(RG, "ns2", "orders")
    with pytest.raises(ResourceNotFoundError):
        eh.event_hubs.get(RG, "ns2", "orders")


def test_consumer_groups(eh):
    eh.namespaces.begin_create_or_update(RG, "ns3", EHNamespace(location="eastus")).result()
    eh.event_hubs.create_or_update(RG, "ns3", "feed", Eventhub())
    assert [g.name for g in eh.consumer_groups.list_by_event_hub(RG, "ns3", "feed")] == ["$Default"]
    g = eh.consumer_groups.create_or_update(RG, "ns3", "feed", "analytics", ConsumerGroup(user_metadata="m"))
    assert g.name == "analytics" and g.user_metadata == "m"
    assert eh.consumer_groups.get(RG, "ns3", "feed", "analytics").user_metadata == "m"
    assert sorted(x.name for x in eh.consumer_groups.list_by_event_hub(RG, "ns3", "feed")) == ["$Default", "analytics"]
    eh.consumer_groups.delete(RG, "ns3", "feed", "analytics")
    with pytest.raises(ResourceNotFoundError):
        eh.consumer_groups.get(RG, "ns3", "feed", "analytics")
    eh.event_hubs.delete(RG, "ns3", "feed")
    with pytest.raises(ResourceNotFoundError):
        eh.consumer_groups.get(RG, "ns3", "feed", "analytics")
