# verifies(L2): ibm/vpc: list_load_balancer_profiles, create_load_balancer, get_load_balancer, list_load_balancers, update_load_balancer, delete_load_balancer
# verifies(L2): ibm/vpc: create_load_balancer_listener, get_load_balancer_listener, list_load_balancer_listeners, update_load_balancer_listener, delete_load_balancer_listener
# verifies(L2): ibm/vpc: create_load_balancer_pool, get_load_balancer_pool, list_load_balancer_pools, update_load_balancer_pool, delete_load_balancer_pool
# verifies(L2): ibm/vpc: create_load_balancer_pool_member, get_load_balancer_pool_member, list_load_balancer_pool_members, update_load_balancer_pool_member, delete_load_balancer_pool_member
import uuid

import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_vpc import VpcV1


@pytest.fixture
def vpc(mcle):
    client = VpcV1(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    client.set_service_url(mcle + "/v1")
    client.set_default_headers({"Host": "us-south.iaas.cloud.ibm.com"})
    return client


def status(fn, *a, **kw):
    with pytest.raises(ApiException) as e:
        fn(*a, **kw)
    return e.value.status_code


@pytest.fixture
def subnet(vpc):
    v = vpc.create_vpc(name="lb-" + uuid.uuid4().hex[:8]).get_result()
    return vpc.create_subnet(subnet_prototype={
        "vpc": {"id": v["id"]}, "name": "sn-" + uuid.uuid4().hex[:8], "zone": {"name": "us-south-1"},
        "total_ipv4_address_count": 256}).get_result()


def test_load_balancer_lifecycle(vpc, subnet):
    profiles = vpc.list_load_balancer_profiles().get_result()["profiles"]
    assert profiles and all(p["name"] for p in profiles)

    lb = vpc.create_load_balancer(is_public=True, subnets=[{"id": subnet["id"]}], name="front",
                                  profile={"name": "dynamic"}).get_result()
    lid = lb["id"]
    assert lb["name"] == "front" and lb["is_public"] is True and lb["provisioning_status"] in ("active", "create_pending")
    assert lb["subnets"][0]["id"] == subnet["id"] and lb["hostname"]
    assert lid in [x["id"] for x in vpc.list_load_balancers().get_result()["load_balancers"]]
    assert vpc.get_load_balancer(lid).get_result()["name"] == "front"
    upd = vpc.update_load_balancer(lid, {"name": "front2"}).get_result()
    assert upd["name"] == "front2"
    assert vpc.get_load_balancer(lid).get_result()["name"] == "front2"

    assert status(vpc.get_load_balancer, "r006-00000000-0000-0000-0000-000000000000") == 404
    vpc.delete_load_balancer(lid)
    assert status(vpc.get_load_balancer, lid) == 404


def test_pools_members_and_listeners(vpc, subnet):
    lb = vpc.create_load_balancer(is_public=False, subnets=[{"id": subnet["id"]}], name="lb").get_result()
    lid = lb["id"]
    hm = {"delay": 5, "max_retries": 2, "timeout": 2, "type": "http", "url_path": "/health"}
    pool = vpc.create_load_balancer_pool(lid, algorithm="round_robin", protocol="http", health_monitor=hm,
                                         name="pool-a").get_result()
    pid = pool["id"]
    assert pool["algorithm"] == "round_robin" and pool["protocol"] == "http" and pool["name"] == "pool-a"
    assert pool["health_monitor"]["url_path"] == "/health"
    assert [p["id"] for p in vpc.list_load_balancer_pools(lid).get_result()["pools"]] == [pid]
    assert vpc.get_load_balancer_pool(lid, pid).get_result()["name"] == "pool-a"
    upd = vpc.update_load_balancer_pool(lid, pid, {"algorithm": "least_connections", "name": "pool-b"}).get_result()
    assert upd["algorithm"] == "least_connections" and upd["name"] == "pool-b"
    assert status(vpc.create_load_balancer_pool, lid, algorithm="bogus", protocol="http", health_monitor=hm) == 400

    m = vpc.create_load_balancer_pool_member(lid, pid, port=8080, target={"address": "10.240.0.5"}, weight=50).get_result()
    mid = m["id"]
    assert m["port"] == 8080 and m["weight"] == 50 and m["target"]["address"] == "10.240.0.5"
    assert status(vpc.create_load_balancer_pool_member, lid, pid, port=8080, target={"address": "10.240.0.5"}) == 409
    vpc.create_load_balancer_pool_member(lid, pid, port=8081, target={"address": "10.240.0.5"})
    assert len(vpc.list_load_balancer_pool_members(lid, pid).get_result()["members"]) == 2
    assert vpc.get_load_balancer_pool_member(lid, pid, mid).get_result()["port"] == 8080
    um = vpc.update_load_balancer_pool_member(lid, pid, mid, {"weight": 10, "port": 9090}).get_result()
    assert um["weight"] == 10 and um["port"] == 9090
    vpc.delete_load_balancer_pool_member(lid, pid, mid)
    assert status(vpc.get_load_balancer_pool_member, lid, pid, mid) == 404

    ls = vpc.create_load_balancer_listener(lid, protocol="http", port=80, default_pool={"id": pid}).get_result()
    sid = ls["id"]
    assert ls["port"] == 80 and ls["protocol"] == "http" and ls["default_pool"]["id"] == pid
    assert status(vpc.create_load_balancer_listener, lid, protocol="http", port=80) == 409
    assert [x["id"] for x in vpc.list_load_balancer_listeners(lid).get_result()["listeners"]] == [sid]
    assert vpc.get_load_balancer_listener(lid, sid).get_result()["port"] == 80
    ul = vpc.update_load_balancer_listener(lid, sid, {"port": 8000, "connection_limit": 100}).get_result()
    assert ul["port"] == 8000 and ul["connection_limit"] == 100

    assert status(vpc.delete_load_balancer_pool, lid, pid) == 409
    vpc.delete_load_balancer_listener(lid, sid)
    assert status(vpc.get_load_balancer_listener, lid, sid) == 404
    vpc.delete_load_balancer_pool(lid, pid)
    assert status(vpc.get_load_balancer_pool, lid, pid) == 404
    vpc.delete_load_balancer(lid)
