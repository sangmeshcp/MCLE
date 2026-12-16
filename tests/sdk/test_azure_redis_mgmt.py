# verifies(L2): azure/redis: Redis_Create, Redis_Get, Redis_Update, Redis_Delete, Redis_ListBySubscription, Redis_ListByResourceGroup, Redis_ListKeys
# verifies(L2): azure/redis: FirewallRules_CreateOrUpdate, FirewallRules_Get, FirewallRules_Delete, FirewallRules_List
# verifies(L2): azure/redis: PatchSchedules_CreateOrUpdate, PatchSchedules_Get, PatchSchedules_Delete, PatchSchedules_ListByRedisResource
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.redis import RedisManagementClient
from azure.mgmt.redis.models import (
    RedisCreateParameters,
    RedisFirewallRule,
    RedisPatchSchedule,
    RedisUpdateParameters,
    ScheduleEntry,
    Sku,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-redis"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def redis(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    return RedisManagementClient(_UnusedCredential(), SUB, **kw)


def test_cache_lifecycle(redis):
    cache = redis.redis.begin_create(
        RG, "cache1",
        RedisCreateParameters(location="eastus", sku=Sku(name="Standard", family="C", capacity=1), tags={"env": "t"}),
    ).result()
    assert cache.name == "cache1" and cache.host_name == "cache1.redis.cache.windows.net"
    assert cache.ssl_port == 6380
    got = redis.redis.get(RG, "cache1")
    assert got.tags == {"env": "t"}
    up = redis.redis.begin_update(RG, "cache1", RedisUpdateParameters(tags={"env": "u"})).result()
    assert up.tags == {"env": "u"}
    assert [c.name for c in redis.redis.list_by_resource_group(RG)].count("cache1") == 1
    assert [c.name for c in redis.redis.list_by_subscription()].count("cache1") == 1
    keys = redis.redis.list_keys(RG, "cache1")
    assert keys.primary_key and keys.secondary_key and keys.primary_key != keys.secondary_key
    redis.redis.begin_delete(RG, "cache1").result()
    with pytest.raises(ResourceNotFoundError):
        redis.redis.get(RG, "cache1")


def test_firewall_and_patch(redis):
    redis.redis.begin_create(
        RG, "cache2", RedisCreateParameters(location="eastus", sku=Sku(name="Premium", family="P", capacity=1)),
    ).result()
    rule = redis.firewall_rules.create_or_update(RG, "cache2", "office", RedisFirewallRule(start_ip="10.0.0.1", end_ip="10.0.0.9"))
    assert rule.start_ip == "10.0.0.1" and rule.end_ip == "10.0.0.9"
    assert redis.firewall_rules.get(RG, "cache2", "office").end_ip == "10.0.0.9"
    assert [r.name for r in redis.firewall_rules.list(RG, "cache2")] == ["office"]
    redis.firewall_rules.delete(RG, "cache2", "office")
    with pytest.raises(ResourceNotFoundError):
        redis.firewall_rules.get(RG, "cache2", "office")

    sched = RedisPatchSchedule(schedule_entries=[ScheduleEntry(day_of_week="Monday", start_hour_utc=3)])
    ps = redis.patch_schedules.create_or_update(RG, "cache2", "default", sched)
    assert ps.schedule_entries[0].day_of_week == "Monday" and ps.schedule_entries[0].start_hour_utc == 3
    assert redis.patch_schedules.get(RG, "cache2", "default").schedule_entries[0].start_hour_utc == 3
    assert len(list(redis.patch_schedules.list_by_redis_resource(RG, "cache2"))) == 1
    redis.patch_schedules.delete(RG, "cache2", "default")
    with pytest.raises(ResourceNotFoundError):
        redis.patch_schedules.get(RG, "cache2", "default")
