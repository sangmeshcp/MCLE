# verifies(L2): ibm/dnssvcs: create_custom_resolver, list_custom_resolvers, get_custom_resolver, update_custom_resolver, delete_custom_resolver
# verifies(L2): ibm/dnssvcs: add_custom_resolver_location, update_custom_resolver_location, delete_custom_resolver_location, update_cr_locations_order
# verifies(L2): ibm/dnssvcs: create_forwarding_rule, list_forwarding_rules, get_forwarding_rule, update_forwarding_rule, delete_forwarding_rule
# verifies(L2): ibm/dnssvcs: clear_custom_resolver_cache, list_clear_cache_actions, get_clear_cache_action
# verifies(L2): ibm/dnssvcs: create_pool, list_pools, get_pool, update_pool, delete_pool
# verifies(L2): ibm/dnssvcs: create_monitor, list_monitors, get_monitor, update_monitor, delete_monitor
# verifies(L2): ibm/dnssvcs: create_load_balancer, list_load_balancers, get_load_balancer, update_load_balancer, delete_load_balancer
from ibm_cloud_networking_services import DnsSvcsV1
from ibm_platform_services import ResourceControllerV2

from test_ibm_users_roles import client, enforcing, status, world  # noqa: F401  (fixture)

SUBNET = "crn:v1:bluemix:public:is:us-south-1:a/acc::subnet:0717-%d"


def dns_client(world, headers):  # noqa: F811
    c = client(DnsSvcsV1, world, "api.dns-svcs.cloud.ibm.com", headers)
    c.set_service_url(f"{world.url}/v1")
    return c


def instance(world):  # noqa: F811
    rc = client(ResourceControllerV2, world, "resource-controller.cloud.ibm.com", world.admin)
    return rc.create_resource_instance(name="dns", target="global", resource_group="default",
                                       resource_plan_id="dns-svcs-standard-dns").get_result()["guid"]


def test_custom_resolver_and_cache(world):  # noqa: F811
    guid = instance(world)
    c = dns_client(world, world.admin)
    made = c.create_custom_resolver(guid, name="res", locations=[{"subnet_crn": SUBNET % 1}]).get_result()
    rid = made["id"]
    assert made["enabled"] is False
    assert c.update_custom_resolver(guid, rid, description="d").get_result()["description"] == "d"
    first = made["locations"][0]["id"]
    assert status(c.update_custom_resolver, guid, rid, enabled=True) == 400
    c.update_custom_resolver_location(guid, rid, first, enabled=True)
    assert c.update_custom_resolver(guid, rid, enabled=True).get_result()["health"] == "HEALTHY"
    second = c.add_custom_resolver_location(guid, rid, subnet_crn=SUBNET % 2).get_result()["id"]
    ordered = c.update_cr_locations_order(guid, rid, locations=[second, first]).get_result()
    assert [x["id"] for x in ordered["locations"]] == [second, first]
    c.delete_custom_resolver_location(guid, rid, second)
    assert len(c.get_custom_resolver(guid, rid).get_result()["locations"]) == 1
    assert [r["id"] for r in c.list_custom_resolvers(guid).get_result()["custom_resolvers"]] == [rid]

    rule = c.create_forwarding_rule(guid, rid, type="zone", match="corp.example.com",
                                    forward_to=["10.0.0.1"]).get_result()
    c.update_forwarding_rule(guid, rid, rule["id"], forward_to=["10.0.0.2"])
    assert c.get_forwarding_rule(guid, rid, rule["id"]).get_result()["forward_to"] == ["10.0.0.2"]
    rules = c.list_forwarding_rules(guid, rid).get_result()["forwarding_rules"]
    assert sorted(r["type"] for r in rules) == ["default", "zone"]
    default = next(r["id"] for r in rules if r["type"] == "default")
    assert status(c.delete_forwarding_rule, guid, rid, default) == 400
    c.delete_forwarding_rule(guid, rid, rule["id"])

    # The oldest supported SDK has no cache-clearing methods.
    if hasattr(c, "clear_custom_resolver_cache"):
        action = c.clear_custom_resolver_cache(guid, rid).get_result()
        assert c.get_clear_cache_action(guid, rid, action["id"]).get_result()["status"] == "success"
        assert c.list_clear_cache_actions(guid, rid).get_result()["count"] == 1
        with enforcing(world.url):
            assert status(dns_client(world, world.user).clear_custom_resolver_cache, guid, rid) == 403
    assert status(c.delete_custom_resolver, guid, rid) == 400
    c.update_custom_resolver(guid, rid, enabled=False)
    c.delete_custom_resolver(guid, rid)
    assert status(c.get_custom_resolver, guid, rid) == 404


def test_global_load_balancer(world):  # noqa: F811
    guid = instance(world)
    c = dns_client(world, world.admin)
    zone = c.create_dnszone(guid, name="glb.example.com").get_result()["id"]
    monitor = c.create_monitor(guid, name="http", type="HTTP", port=8080, path="/health").get_result()["id"]
    pool = c.create_pool(guid, name="pool", monitor=monitor,
                         origins=[{"name": "a", "address": "10.0.0.5"}]).get_result()
    assert pool["health"] == "HEALTHY" and pool["origins"][0]["enabled"]
    assert status(c.create_pool, guid, name="bad", origins=[]) == 400
    assert status(c.delete_monitor, guid, monitor) == 409
    lb = c.create_load_balancer(guid, zone, name="www", fallback_pool=pool["id"],
                                default_pools=[pool["id"]]).get_result()
    assert lb["name"] == "www.glb.example.com"
    assert c.update_load_balancer(guid, zone, lb["id"], ttl=120).get_result()["ttl"] == 120
    assert c.get_load_balancer(guid, zone, lb["id"]).get_result()["fallback_pool"] == pool["id"]
    assert c.list_load_balancers(guid, zone).get_result()["total_count"] == 1
    assert c.update_pool(guid, pool["id"], description="x").get_result()["description"] == "x"
    assert c.get_pool(guid, pool["id"]).get_result()["monitor"] == monitor
    assert c.list_pools(guid).get_result()["total_count"] == 1
    assert c.update_monitor(guid, monitor, interval=120).get_result()["interval"] == 120
    assert c.get_monitor(guid, monitor).get_result()["port"] == 8080
    assert c.list_monitors(guid).get_result()["total_count"] == 1
    assert status(c.delete_pool, guid, pool["id"]) == 409
    with enforcing(world.url):
        assert status(dns_client(world, world.user).delete_load_balancer, guid, zone, lb["id"]) == 403
    c.delete_load_balancer(guid, zone, lb["id"])
    c.delete_pool(guid, pool["id"])
    c.delete_monitor(guid, monitor)
    assert status(c.get_pool, guid, pool["id"]) == 404
