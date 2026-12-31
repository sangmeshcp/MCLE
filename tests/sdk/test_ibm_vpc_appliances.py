# verifies(L2): ibm/vpc: create_instance_group, list_instance_groups, get_instance_group, update_instance_group, delete_instance_group
# verifies(L2): ibm/vpc: create_instance_group_manager, list_instance_group_managers, get_instance_group_manager, update_instance_group_manager, delete_instance_group_manager
# verifies(L2): ibm/vpc: create_instance_group_manager_policy, list_instance_group_manager_policies, get_instance_group_manager_policy, update_instance_group_manager_policy, delete_instance_group_manager_policy
# verifies(L2): ibm/vpc: create_instance_group_manager_action, list_instance_group_manager_actions, get_instance_group_manager_action, update_instance_group_manager_action, delete_instance_group_manager_action
# verifies(L2): ibm/vpc: list_instance_group_memberships, get_instance_group_membership, update_instance_group_membership, delete_instance_group_membership, delete_instance_group_memberships, delete_instance_group_load_balancer
# verifies(L2): ibm/vpc: create_vpn_gateway, list_vpn_gateways, get_vpn_gateway, update_vpn_gateway, delete_vpn_gateway
# verifies(L2): ibm/vpc: create_vpn_gateway_connection, list_vpn_gateway_connections, get_vpn_gateway_connection, update_vpn_gateway_connection, delete_vpn_gateway_connection
# verifies(L2): ibm/vpc: list_vpn_gateway_connections_local_cidrs, add_vpn_gateway_connections_local_cidr, check_vpn_gateway_connections_local_cidr, remove_vpn_gateway_connections_local_cidr
# verifies(L2): ibm/vpc: list_vpn_gateway_connections_peer_cidrs, add_vpn_gateway_connections_peer_cidr, check_vpn_gateway_connections_peer_cidr, remove_vpn_gateway_connections_peer_cidr
# verifies(L2): ibm/vpc: create_ike_policy, list_ike_policies, get_ike_policy, update_ike_policy, delete_ike_policy, list_ike_policy_connections
# verifies(L2): ibm/vpc: create_ipsec_policy, list_ipsec_policies, get_ipsec_policy, update_ipsec_policy, delete_ipsec_policy, list_ipsec_policy_connections
# verifies(L2): ibm/vpc: create_load_balancer_listener_policy, list_load_balancer_listener_policies, get_load_balancer_listener_policy, update_load_balancer_listener_policy, delete_load_balancer_listener_policy
# verifies(L2): ibm/vpc: create_load_balancer_listener_policy_rule, list_load_balancer_listener_policy_rules, get_load_balancer_listener_policy_rule, update_load_balancer_listener_policy_rule, delete_load_balancer_listener_policy_rule, replace_load_balancer_pool_members
# verifies(L2): ibm/vpc: create_endpoint_gateway, list_endpoint_gateways, get_endpoint_gateway, update_endpoint_gateway, delete_endpoint_gateway
# verifies(L2): ibm/vpc: list_endpoint_gateway_ips, get_endpoint_gateway_ip, add_endpoint_gateway_ip, remove_endpoint_gateway_ip, create_security_group_target_binding, delete_security_group_target_binding
# verifies(L2): ibm/vpc: create_public_address_range, list_public_address_ranges, get_public_address_range, update_public_address_range, delete_public_address_range
# verifies(L2): ibm/vpc: create_dedicated_host, list_dedicated_hosts, get_dedicated_host, update_dedicated_host, delete_dedicated_host, list_dedicated_host_profiles, get_dedicated_host_profile
# verifies(L2): ibm/vpc: create_dedicated_host_group, list_dedicated_host_groups, get_dedicated_host_group, update_dedicated_host_group, delete_dedicated_host_group
# verifies(L2): ibm/vpc: create_placement_group, list_placement_groups, get_placement_group, update_placement_group, delete_placement_group
# verifies(L2): ibm/vpc: create_image, update_image, delete_image
from ibm_vpc import VpcV1

from test_ibm_users_roles import client, enforcing, status, world  # noqa: F401  (fixture)

HOST = "us-south.iaas.cloud.ibm.com"
ZONE = {"name": "us-south-1"}


def vpc_client(world, headers):  # noqa: F811
    c = client(VpcV1, world, HOST, headers)
    c.set_service_url(f"{world.url}/v1")
    return c


def network(v, name):
    vpc = v.create_vpc(name=name).get_result()
    subnet = v.create_subnet({"name": name + "-sub", "vpc": {"id": vpc["id"]}, "zone": ZONE,
                              "total_ipv4_address_count": 64}).get_result()
    return vpc, subnet


def test_instance_groups(world):  # noqa: F811
    v = vpc_client(world, world.admin)
    vpc, subnet = network(v, "grp")
    image = v.list_images().get_result()["images"][0]["id"]
    template = v.create_instance_template({
        "name": "grp-tmpl", "profile": {"name": "bx2-2x8"}, "zone": ZONE, "image": {"id": image},
        "vpc": {"id": vpc["id"]}, "primary_network_interface": {"subnet": {"id": subnet["id"]}}}).get_result()
    lb = v.create_load_balancer(is_public=False, subnets=[{"id": subnet["id"]}], name="grp-lb").get_result()
    pool = v.create_load_balancer_pool(lb["id"], algorithm="round_robin", protocol="http", name="grp-pool",
                                       health_monitor={"delay": 5, "max_retries": 2, "timeout": 2,
                                                       "type": "http"}).get_result()

    g = v.create_instance_group(name="web", instance_template={"id": template["id"]},
                                subnets=[{"id": subnet["id"]}], membership_count=2,
                                load_balancer_pool={"id": pool["id"]}, application_port=8080).get_result()
    gid = g["id"]
    assert g["status"] == "healthy" and g["membership_count"] == 2 and g["vpc"]["id"] == vpc["id"]
    assert [x["id"] for x in v.list_instance_groups().get_result()["instance_groups"]] == [gid]
    members = v.list_instance_group_memberships(gid).get_result()["memberships"]
    names = {i["name"] for i in v.list_instances().get_result()["instances"]}
    assert len(members) == 2 and {m["instance"]["name"] for m in members} <= names
    assert len(v.list_load_balancer_pool_members(lb["id"], pool["id"]).get_result()["members"]) == 2
    assert status(v.delete_subnet, subnet["id"]) == 409
    assert status(v.delete_instance_template, template["id"]) == 409

    v.update_instance_group(gid, {"membership_count": 3, "name": "web2"})
    assert v.get_instance_group(gid).get_result()["membership_count"] == 3
    m = v.list_instance_group_memberships(gid).get_result()["memberships"][0]
    v.update_instance_group_membership(gid, m["id"], {"name": "first"})
    assert v.get_instance_group_membership(gid, m["id"]).get_result()["name"] == "first"
    v.delete_instance_group_membership(gid, m["id"])
    assert v.get_instance_group(gid).get_result()["membership_count"] == 2
    assert status(v.get_instance, m["instance"]["id"]) == 404

    mgr = v.create_instance_group_manager(gid, {"manager_type": "autoscale", "name": "auto",
                                               "min_membership_count": 3,
                                               "max_membership_count": 4}).get_result()
    assert v.get_instance_group(gid).get_result()["membership_count"] == 3
    assert status(v.update_instance_group, gid, {"membership_count": 9}) == 400
    assert [x["id"] for x in v.list_instance_group_managers(gid).get_result()["managers"]] == [mgr["id"]]
    v.update_instance_group_manager(gid, mgr["id"], {"cooldown": 120})
    assert v.get_instance_group_manager(gid, mgr["id"]).get_result()["cooldown"] == 120
    policy = v.create_instance_group_manager_policy(gid, mgr["id"], {
        "name": "cpu", "metric_type": "cpu", "metric_value": 70, "policy_type": "target"}).get_result()
    listed = v.list_instance_group_manager_policies(gid, mgr["id"]).get_result()["policies"]
    assert [x["id"] for x in listed] == [policy["id"]]
    v.update_instance_group_manager_policy(gid, mgr["id"], policy["id"], {"metric_value": 50})
    assert v.get_instance_group_manager_policy(gid, mgr["id"], policy["id"]).get_result()["metric_value"] == 50
    v.delete_instance_group_manager_policy(gid, mgr["id"], policy["id"])

    sched = v.create_instance_group_manager(gid, {"manager_type": "scheduled", "name": "cron"}).get_result()
    action = v.create_instance_group_manager_action(gid, sched["id"], {
        "name": "night", "cron_spec": "0 1 * * *", "group": {"membership_count": 1}}).get_result()
    assert len(v.list_instance_group_manager_actions(gid, sched["id"]).get_result()["actions"]) == 1
    v.update_instance_group_manager_action(gid, sched["id"], action["id"], {"name": "night2"})
    got = v.get_instance_group_manager_action(gid, sched["id"], action["id"]).get_result()
    assert got["name"] == "night2"
    v.delete_instance_group_manager_action(gid, sched["id"], action["id"])
    v.delete_instance_group_manager(gid, sched["id"])
    v.delete_instance_group_manager(gid, mgr["id"])

    other = vpc_client(world, world.user)
    with enforcing(world.url):
        assert status(other.delete_instance_group, gid) == 403
        assert status(other.delete_instance_group_memberships, gid) == 403

    v.delete_instance_group_load_balancer(gid)
    assert v.list_load_balancer_pool_members(lb["id"], pool["id"]).get_result()["members"] == []
    v.delete_instance_group_memberships(gid)
    assert v.get_instance_group(gid).get_result()["membership_count"] == 0
    v.delete_instance_group(gid)
    assert status(v.get_instance_group, gid) == 404
    assert v.list_instances().get_result()["instances"] == []


def test_vpn(world):  # noqa: F811
    v = vpc_client(world, world.admin)
    _, subnet = network(v, "vpn")
    gw = v.create_vpn_gateway({"name": "gw", "subnet": {"id": subnet["id"]}, "mode": "route"}).get_result()
    gid = gw["id"]
    assert gw["lifecycle_state"] == "stable" and len(gw["members"]) == 2
    assert [x["id"] for x in v.list_vpn_gateways().get_result()["vpn_gateways"]] == [gid]
    v.update_vpn_gateway(gid, {"name": "gw2"})
    assert v.get_vpn_gateway(gid).get_result()["name"] == "gw2"

    ike = v.create_ike_policy(authentication_algorithm="sha256", dh_group=14, encryption_algorithm="aes256",
                              ike_version=2, name="ike").get_result()
    assert (ike["authentication_algorithms"], ike["encryption_algorithms"], ike["dh_groups"]) == (
        ["sha256"], ["aes256"], [14])
    ipsec = v.create_ipsec_policy(authentication_algorithm="sha256", encryption_algorithm="aes256",
                                  pfs="group_14", name="ipsec").get_result()
    conn = v.create_vpn_gateway_connection(gid, {
        "name": "c1", "psk": "s3cretkey", "peer": {"address": "203.0.113.9", "cidrs": ["10.9.0.0/24"]},
        "local": {"cidrs": ["10.1.0.0/24"]}, "ike_policy": {"id": ike["id"]},
        "ipsec_policy": {"id": ipsec["id"]}}).get_result()
    cid = conn["id"]
    assert conn["status"] == "down" and conn["status_reasons"]
    assert [x["id"] for x in v.list_vpn_gateway_connections(gid).get_result()["connections"]] == [cid]
    v.update_vpn_gateway_connection(gid, cid, {"name": "c2"})
    assert v.get_vpn_gateway_connection(gid, cid).get_result()["name"] == "c2"

    for side in ("local", "peer"):
        add = getattr(v, f"add_vpn_gateway_connections_{side}_cidr")
        check = getattr(v, f"check_vpn_gateway_connections_{side}_cidr")
        remove = getattr(v, f"remove_vpn_gateway_connections_{side}_cidr")
        show = getattr(v, f"list_vpn_gateway_connections_{side}_cidrs")
        add(gid, cid, "10.7.0.0/24")
        check(gid, cid, "10.7.0.0/24")
        assert "10.7.0.0/24" in show(gid, cid).get_result()[f"{side}_cidrs"]
        remove(gid, cid, "10.7.0.0/24")
        assert status(check, gid, cid, "10.7.0.0/24") == 404

    for noun, p in (("ike", ike), ("ipsec", ipsec)):
        plural = f"{noun}_policies"
        assert [x["id"] for x in getattr(v, f"list_{plural}")().get_result()[plural]] == [p["id"]]
        getattr(v, f"update_{noun}_policy")(p["id"], {"name": noun + "2"})
        assert getattr(v, f"get_{noun}_policy")(p["id"]).get_result()["name"] == noun + "2"
        used = getattr(v, f"list_{noun}_policy_connections")(p["id"]).get_result()["connections"]
        assert [x["id"] for x in used] == [cid]
        assert status(getattr(v, f"delete_{noun}_policy"), p["id"]) == 409

    # The lists replace the single fields, which then say that there are several.
    changed = v.update_ike_policy(ike["id"], {"dh_groups": [19, 14], "encryption_algorithms": ["aes192"]}).get_result()
    assert (changed["dh_groups"], changed["dh_group"]) == ([19, 14], 65535)
    same = v.update_ike_policy(ike["id"], {"dh_group": None, "encryption_algorithms": None}).get_result()
    assert (same["dh_groups"], same["encryption_algorithms"]) == ([19, 14], ["aes192"])
    assert status(v.update_ike_policy, ike["id"], {"dh_groups": [None]}) == 400
    assert (changed["encryption_algorithms"], changed["encryption_algorithm"]) == (["aes192"], "aes192")
    assert status(v.update_ike_policy, ike["id"], {"ike_version": 1}) == 400
    changed = v.update_ipsec_policy(ipsec["id"], {"pfs_groups": ["group_14", "group_19"]}).get_result()
    assert (changed["pfs"], changed["authentication_algorithms"]) == ("multiple", ["sha256"])
    assert status(v.update_ipsec_policy, ipsec["id"], {"pfs": "group_14", "pfs_groups": ["group_14"]}) == 400

    other = vpc_client(world, world.user)
    with enforcing(world.url):
        assert status(other.delete_vpn_gateway, gid) == 403

    v.delete_vpn_gateway_connection(gid, cid)
    v.delete_ike_policy(ike["id"])
    v.delete_ipsec_policy(ipsec["id"])
    v.delete_vpn_gateway(gid)
    assert status(v.get_vpn_gateway, gid) == 404


def test_listener_policies_and_member_replacement(world):  # noqa: F811
    v = vpc_client(world, world.admin)
    _, subnet = network(v, "pol")
    lb = v.create_load_balancer(is_public=True, subnets=[{"id": subnet["id"]}], name="pol-lb").get_result()
    lid = lb["id"]
    pool = v.create_load_balancer_pool(lid, algorithm="round_robin", protocol="http", name="p",
                                       health_monitor={"delay": 5, "max_retries": 2, "timeout": 2,
                                                       "type": "http"}).get_result()
    members = v.replace_load_balancer_pool_members(lid, pool["id"], [
        {"port": 80, "target": {"address": "10.0.0.1"}}, {"port": 80, "target": {"address": "10.0.0.2"}}]).get_result()
    assert len(members["members"]) == 2
    listener = v.create_load_balancer_listener(lid, port=80, protocol="http").get_result()
    ls = listener["id"]
    p = v.create_load_balancer_listener_policy(lid, ls, "forward", 1, name="to-pool",
                                               target={"id": pool["id"]}).get_result()
    pid = p["id"]
    assert p["target"]["id"] == pool["id"]
    assert [x["id"] for x in v.list_load_balancer_listener_policies(lid, ls).get_result()["policies"]] == [pid]
    v.update_load_balancer_listener_policy(lid, ls, pid, {"name": "renamed", "priority": 3})
    assert v.get_load_balancer_listener_policy(lid, ls, pid).get_result()["priority"] == 3
    assert status(v.create_load_balancer_listener_policy, lid, ls, "forward", 20) == 400

    rule = v.create_load_balancer_listener_policy_rule(lid, ls, pid, "contains", "path", "/api").get_result()
    rid = rule["id"]
    got = v.list_load_balancer_listener_policy_rules(lid, ls, pid).get_result()["rules"]
    assert [x["id"] for x in got] == [rid]
    v.update_load_balancer_listener_policy_rule(lid, ls, pid, rid, {"value": "/v2"})
    assert v.get_load_balancer_listener_policy_rule(lid, ls, pid, rid).get_result()["value"] == "/v2"

    other = vpc_client(world, world.user)
    with enforcing(world.url):
        assert status(other.delete_load_balancer_listener_policy, lid, ls, pid) == 403

    v.delete_load_balancer_listener_policy_rule(lid, ls, pid, rid)
    v.delete_load_balancer_listener_policy(lid, ls, pid)
    assert status(v.get_load_balancer_listener_policy, lid, ls, pid) == 404


def test_endpoint_gateways_and_address_ranges(world):  # noqa: F811
    v = vpc_client(world, world.admin)
    vpc, subnet = network(v, "epg")
    egw = v.create_endpoint_gateway({"name": "cloudant", "resource_type": "provider_cloud_service",
                                     "crn": "crn:v1:bluemix:public:cloudantnosqldb:us-south:::"},
                                    {"id": vpc["id"]}, name="egw",
                                    ips=[{"subnet": {"id": subnet["id"]}, "name": "egw-ip"}]).get_result()
    eid = egw["id"]
    assert egw["lifecycle_state"] == "stable" and len(egw["ips"]) == 1
    assert [x["id"] for x in v.list_endpoint_gateways().get_result()["endpoint_gateways"]] == [eid]
    v.update_endpoint_gateway(eid, {"name": "egw2"})
    assert v.get_endpoint_gateway(eid).get_result()["name"] == "egw2"
    ip = v.create_subnet_reserved_ip(subnet["id"], name="second").get_result()
    v.add_endpoint_gateway_ip(eid, ip["id"])
    assert len(v.list_endpoint_gateway_ips(eid).get_result()["ips"]) == 2
    assert v.get_endpoint_gateway_ip(eid, ip["id"]).get_result()["address"] == ip["address"]
    v.remove_endpoint_gateway_ip(eid, ip["id"])
    assert status(v.get_endpoint_gateway_ip, eid, ip["id"]) == 404

    sg = v.create_security_group({"id": vpc["id"]}, name="extra").get_result()
    v.create_security_group_target_binding(sg["id"], eid)
    assert eid in [t["id"] for t in v.list_security_group_targets(sg["id"]).get_result()["targets"]]
    v.delete_security_group_target_binding(sg["id"], eid)
    assert status(v.get_security_group_target, sg["id"], eid) == 404

    par = v.create_public_address_range(16, name="range").get_result()
    assert par["cidr"].endswith("/28") and "target" not in par
    assert len(v.list_public_address_ranges().get_result()["public_address_ranges"]) == 1
    v.update_public_address_range(par["id"], {"name": "range2", "target": {"vpc": {"id": vpc["id"]}, "zone": ZONE}})
    got = v.get_public_address_range(par["id"]).get_result()
    assert got["name"] == "range2" and got["target"]["vpc"]["id"] == vpc["id"]

    other = vpc_client(world, world.user)
    with enforcing(world.url):
        assert status(other.delete_endpoint_gateway, eid) == 403
        assert status(other.delete_public_address_range, par["id"]) == 403

    v.delete_public_address_range(par["id"])
    v.delete_endpoint_gateway(eid)
    assert status(v.get_endpoint_gateway, eid) == 404


def test_dedicated_hosts_placement_groups_and_images(world):  # noqa: F811
    v = vpc_client(world, world.admin)
    profiles = v.list_dedicated_host_profiles().get_result()["profiles"]
    profile = v.get_dedicated_host_profile(profiles[0]["name"]).get_result()
    group = v.create_dedicated_host_group(profile["class"], profile["family"], ZONE, name="hosts").get_result()
    host = v.create_dedicated_host({"name": "h1", "profile": {"name": profile["name"]},
                                    "group": {"id": group["id"]}}).get_result()
    assert host["state"] == "available" and host["group"]["id"] == group["id"]
    assert [h["id"] for h in v.list_dedicated_hosts().get_result()["dedicated_hosts"]] == [host["id"]]
    assert [g["id"] for g in v.list_dedicated_host_groups().get_result()["groups"]] == [group["id"]]
    v.update_dedicated_host(host["id"], {"instance_placement_enabled": False})
    assert not v.get_dedicated_host(host["id"]).get_result()["instance_placement_enabled"]
    v.update_dedicated_host_group(group["id"], {"name": "hosts2"})
    assert v.get_dedicated_host_group(group["id"]).get_result()["name"] == "hosts2"
    assert status(v.delete_dedicated_host_group, group["id"]) == 409

    pg = v.create_placement_group("host_spread", name="spread").get_result()
    assert [p["id"] for p in v.list_placement_groups().get_result()["placement_groups"]] == [pg["id"]]
    v.update_placement_group(pg["id"], {"name": "spread2"})
    assert v.get_placement_group(pg["id"]).get_result()["name"] == "spread2"
    assert status(v.create_placement_group, "pile") == 400

    image = v.create_image({"name": "mine", "file": {"href": "cos://us-south/bucket/disk.qcow2"},
                            "operating_system": {"name": "ubuntu-24-04-amd64"}}).get_result()
    assert image["visibility"] == "private" and image["status"] == "available"
    assert "mine" in [i["name"] for i in v.list_images().get_result()["images"]]
    v.update_image(image["id"], {"name": "mine2"})
    assert v.get_image(image["id"]).get_result()["name"] == "mine2"

    other = vpc_client(world, world.user)
    with enforcing(world.url):
        assert status(other.delete_dedicated_host, host["id"]) == 403
        assert status(other.delete_placement_group, pg["id"]) == 403
        assert status(other.delete_image, image["id"]) == 403

    v.delete_image(image["id"])
    v.delete_placement_group(pg["id"])
    v.delete_dedicated_host(host["id"])
    v.delete_dedicated_host_group(group["id"])
    assert status(v.get_dedicated_host, host["id"]) == 404
