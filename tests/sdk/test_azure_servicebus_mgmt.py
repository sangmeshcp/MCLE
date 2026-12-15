# verifies(L2): azure/servicebus: Namespaces_CreateOrUpdate, Namespaces_Get, Namespaces_Update, Namespaces_Delete, Namespaces_List, Namespaces_ListByResourceGroup
# verifies(L2): azure/servicebus: Namespaces_GetNetworkRuleSet, Namespaces_CreateOrUpdateNetworkRuleSet, Namespaces_ListNetworkRuleSets
# verifies(L2): azure/servicebus: Namespaces_GetAuthorizationRule, Namespaces_CreateOrUpdateAuthorizationRule, Namespaces_DeleteAuthorizationRule, Namespaces_ListAuthorizationRules, Namespaces_ListKeys
# verifies(L2): azure/servicebus: Queues_CreateOrUpdate, Queues_Get, Queues_Delete, Queues_ListByNamespace
# verifies(L2): azure/servicebus: Queues_GetAuthorizationRule, Queues_CreateOrUpdateAuthorizationRule, Queues_DeleteAuthorizationRule, Queues_ListAuthorizationRules, Queues_ListKeys
# verifies(L2): azure/servicebus: Topics_CreateOrUpdate, Topics_Get, Topics_Delete, Topics_ListByNamespace
# verifies(L2): azure/servicebus: Topics_GetAuthorizationRule, Topics_CreateOrUpdateAuthorizationRule, Topics_DeleteAuthorizationRule, Topics_ListAuthorizationRules, Topics_ListKeys
# verifies(L2): azure/servicebus: Subscriptions_CreateOrUpdate, Subscriptions_Get, Subscriptions_Delete, Subscriptions_ListByTopic
# verifies(L2): azure/servicebus: Rules_CreateOrUpdate, Rules_Get, Rules_Delete, Rules_ListBySubscriptions
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.servicebus import ServiceBusManagementClient
from azure.mgmt.servicebus.models import (NetworkRuleSet, Rule, SBNamespace, SBQueue, SBSubscription, SBTopic,
                                          SBAuthorizationRule, SqlFilter)

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-sb"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def sb(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    return ServiceBusManagementClient(_UnusedCredential(), SUB, **kw)


def namespace(sb, name):
    return sb.namespaces.begin_create_or_update(RG, name, SBNamespace(location="eastus", tags={"env": "t"})).result()


def test_namespaces(sb):
    ns = namespace(sb, "sbns1")
    assert ns.name == "sbns1" and ns.provisioning_state == "Succeeded"
    assert sb.namespaces.get(RG, "sbns1").tags == {"env": "t"}
    assert sb.namespaces.update(RG, "sbns1", SBNamespace(location="eastus", tags={"env": "u"})).tags == {"env": "u"}
    assert [n.name for n in sb.namespaces.list_by_resource_group(RG)].count("sbns1") == 1
    assert [n.name for n in sb.namespaces.list()].count("sbns1") == 1

    assert "RootManageSharedAccessKey" in [r.name for r in sb.namespaces.list_authorization_rules(RG, "sbns1")]
    rule = sb.namespaces.create_or_update_authorization_rule(RG, "sbns1", "send", SBAuthorizationRule(rights=["Send"]))
    assert rule.rights == ["Send"]
    assert sb.namespaces.get_authorization_rule(RG, "sbns1", "send").name == "send"
    keys = sb.namespaces.list_keys(RG, "sbns1", "send")
    assert keys.primary_key and keys.primary_connection_string
    sb.namespaces.delete_authorization_rule(RG, "sbns1", "send")
    with pytest.raises(ResourceNotFoundError):
        sb.namespaces.get_authorization_rule(RG, "sbns1", "send")

    assert sb.namespaces.get_network_rule_set(RG, "sbns1").default_action == "Allow"
    nrs = sb.namespaces.create_or_update_network_rule_set(RG, "sbns1", NetworkRuleSet(default_action="Deny"))
    assert nrs.default_action == "Deny"
    assert [n.default_action for n in sb.namespaces.list_network_rule_sets(RG, "sbns1")] == ["Deny"]

    sb.namespaces.begin_delete(RG, "sbns1").result()
    with pytest.raises(ResourceNotFoundError):
        sb.namespaces.get(RG, "sbns1")


def test_queues(sb):
    namespace(sb, "sbns2")
    q = sb.queues.create_or_update(RG, "sbns2", "orders", SBQueue(max_delivery_count=7, requires_session=False))
    assert q.name == "orders" and q.max_delivery_count == 7
    assert sb.queues.get(RG, "sbns2", "orders").max_delivery_count == 7
    assert [x.name for x in sb.queues.list_by_namespace(RG, "sbns2")] == ["orders"]

    sb.queues.create_or_update_authorization_rule(RG, "sbns2", "orders", "listen", SBAuthorizationRule(rights=["Listen"]))
    assert sb.queues.get_authorization_rule(RG, "sbns2", "orders", "listen").rights == ["Listen"]
    assert "listen" in [r.name for r in sb.queues.list_authorization_rules(RG, "sbns2", "orders")]
    assert sb.queues.list_keys(RG, "sbns2", "orders", "listen").primary_key
    sb.queues.delete_authorization_rule(RG, "sbns2", "orders", "listen")
    with pytest.raises(ResourceNotFoundError):
        sb.queues.get_authorization_rule(RG, "sbns2", "orders", "listen")

    sb.queues.delete(RG, "sbns2", "orders")
    with pytest.raises(ResourceNotFoundError):
        sb.queues.get(RG, "sbns2", "orders")


def test_topics_subscriptions_rules(sb):
    namespace(sb, "sbns3")
    t = sb.topics.create_or_update(RG, "sbns3", "events", SBTopic(enable_partitioning=False))
    assert t.name == "events"
    assert [x.name for x in sb.topics.list_by_namespace(RG, "sbns3")] == ["events"]
    assert sb.topics.get(RG, "sbns3", "events").name == "events"

    sb.topics.create_or_update_authorization_rule(RG, "sbns3", "events", "manage", SBAuthorizationRule(rights=["Manage", "Listen", "Send"]))
    assert sb.topics.get_authorization_rule(RG, "sbns3", "events", "manage").name == "manage"
    assert "manage" in [r.name for r in sb.topics.list_authorization_rules(RG, "sbns3", "events")]
    assert sb.topics.list_keys(RG, "sbns3", "events", "manage").primary_key
    sb.topics.delete_authorization_rule(RG, "sbns3", "events", "manage")
    with pytest.raises(ResourceNotFoundError):
        sb.topics.get_authorization_rule(RG, "sbns3", "events", "manage")

    s = sb.subscriptions.create_or_update(RG, "sbns3", "events", "audit", SBSubscription(max_delivery_count=4))
    assert s.name == "audit" and s.max_delivery_count == 4
    assert sb.subscriptions.get(RG, "sbns3", "events", "audit").max_delivery_count == 4
    assert [x.name for x in sb.subscriptions.list_by_topic(RG, "sbns3", "events")] == ["audit"]

    r = sb.rules.create_or_update(RG, "sbns3", "events", "audit", "only-a",
                                  Rule(filter_type="SqlFilter", sql_filter=SqlFilter(sql_expression="kind = 'a'")))
    assert r.name == "only-a"
    assert sb.rules.get(RG, "sbns3", "events", "audit", "only-a").sql_filter.sql_expression == "kind = 'a'"
    assert "only-a" in [x.name for x in sb.rules.list_by_subscriptions(RG, "sbns3", "events", "audit")]
    sb.rules.delete(RG, "sbns3", "events", "audit", "only-a")
    with pytest.raises(ResourceNotFoundError):
        sb.rules.get(RG, "sbns3", "events", "audit", "only-a")

    sb.subscriptions.delete(RG, "sbns3", "events", "audit")
    with pytest.raises(ResourceNotFoundError):
        sb.subscriptions.get(RG, "sbns3", "events", "audit")
    sb.topics.delete(RG, "sbns3", "events")
    with pytest.raises(ResourceNotFoundError):
        sb.topics.get(RG, "sbns3", "events")
