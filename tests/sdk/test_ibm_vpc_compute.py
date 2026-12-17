# verifies(L2): ibm/vpc: create_key, get_key, list_keys, update_key, delete_key
# verifies(L2): ibm/vpc: list_images, get_image, list_instance_profiles, get_instance_profile, list_volume_profiles
# verifies(L2): ibm/vpc: create_volume, get_volume, list_volumes, update_volume, delete_volume
# verifies(L2): ibm/vpc: create_instance, get_instance, list_instances, update_instance, delete_instance, get_instance_initialization, create_instance_action
# verifies(L2): ibm/vpc: list_instance_network_interfaces, get_instance_network_interface, list_instance_volume_attachments, get_instance_volume_attachment
# verifies(L2): ibm/vpc: create_security_group, get_security_group, list_security_groups, update_security_group, delete_security_group
# verifies(L2): ibm/vpc: create_security_group_rule, get_security_group_rule, list_security_group_rules, update_security_group_rule, delete_security_group_rule, list_security_group_targets, get_security_group_target
import uuid

import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_vpc import VpcV1

PUBLIC_KEY = ("ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC7tLQ4GkVn0nA9r3g6Qy2m1vE4Q0xK8d5rJ0fWnqZc3Y9bU2sPpH6V1tLwR7aXo"
              "eN4uC5yT8zM0jF2kD9hG3sB6vQ1wE7rY5tU8iO0pA4sD7fG2hJ5kL8zX1cV4bN7mQ0wE3rT6yU9iO2pA5sD8fG1hJ4kL7zX0cV3bN6mQ9w"
              "E2rT5yU8iO1pA4sD7fG0hJ3kL6zX9cV2bN5mQ8wE1rT4yU7iO0pA3sD6fG9hJ2kL5zX8cV1bN4mQ7wE0r test@example")


@pytest.fixture
def vpc_client(mcle):
    c = VpcV1(version="2024-06-01", authenticator=IAMAuthenticator("any-api-key", url=mcle))
    c.set_service_url(mcle + "/v1")
    c.set_default_headers({"Host": "us-south.iaas.cloud.ibm.com"})
    return c


def status(fn, *a, **kw):
    with pytest.raises(ApiException) as e:
        fn(*a, **kw)
    return e.value.status_code


@pytest.fixture
def net(vpc_client):
    c = vpc_client
    vpc = c.create_vpc(name="vpc-" + uuid.uuid4().hex[:8]).get_result()
    subnet = c.create_subnet(subnet_prototype={
        "name": "sn-" + uuid.uuid4().hex[:8], "vpc": {"id": vpc["id"]}, "total_ipv4_address_count": 256,
        "zone": {"name": "us-south-1"}}).get_result()
    return vpc, subnet


def test_keys(vpc_client):
    c = vpc_client
    name = "key-" + uuid.uuid4().hex[:8]
    k = c.create_key(public_key=PUBLIC_KEY, name=name, type="rsa").get_result()
    assert k["name"] == name and k["type"] == "rsa" and k["fingerprint"].startswith("SHA256:")
    assert k["id"] in [x["id"] for x in c.list_keys().get_result()["keys"]]
    assert c.get_key(k["id"]).get_result()["name"] == name
    assert c.update_key(k["id"], {"name": "renamed"}).get_result()["name"] == "renamed"
    c.delete_key(k["id"])
    assert status(c.get_key, k["id"]) == 404


def test_catalog(vpc_client):
    c = vpc_client
    images = c.list_images().get_result()["images"]
    assert images
    assert c.get_image(images[0]["id"]).get_result()["id"] == images[0]["id"]
    profiles = c.list_instance_profiles().get_result()["profiles"]
    assert profiles
    assert c.get_instance_profile(profiles[0]["name"]).get_result()["name"] == profiles[0]["name"]
    assert c.list_volume_profiles().get_result()["profiles"]


def test_volumes(vpc_client):
    c = vpc_client
    v = c.create_volume(volume_prototype={"name": "data", "profile": {"name": "general-purpose"},
                                          "zone": {"name": "us-south-1"}, "capacity": 100}).get_result()
    assert v["name"] == "data" and v["capacity"] == 100 and v["status"] == "available"
    assert v["id"] in [x["id"] for x in c.list_volumes().get_result()["volumes"]]
    assert c.get_volume(v["id"]).get_result()["id"] == v["id"]
    u = c.update_volume(v["id"], {"name": "data2", "capacity": 200}).get_result()
    assert u["name"] == "data2" and u["capacity"] == 200
    c.delete_volume(v["id"])
    assert status(c.get_volume, v["id"]) == 404


def test_instances(vpc_client, net):
    c = vpc_client
    vpc, subnet = net
    image = c.list_images().get_result()["images"][0]
    vol = c.create_volume(volume_prototype={"name": "extra", "profile": {"name": "general-purpose"},
                                            "zone": {"name": "us-south-1"}, "capacity": 20}).get_result()
    inst = c.create_instance(instance_prototype={
        "name": "vm", "zone": {"name": "us-south-1"}, "vpc": {"id": vpc["id"]}, "profile": {"name": "bx2-2x8"},
        "image": {"id": image["id"]},
        "primary_network_interface": {"subnet": {"id": subnet["id"]}, "name": "eth0"},
        "volume_attachments": [{"volume": {"id": vol["id"]}, "name": "att", "delete_volume_on_instance_delete": False}],
    }).get_result()
    assert inst["name"] == "vm" and inst["profile"]["name"] == "bx2-2x8"
    assert inst["status"] in ("pending", "running")
    assert inst["id"] in [x["id"] for x in c.list_instances().get_result()["instances"]]
    assert c.get_instance(inst["id"]).get_result()["vpc"]["id"] == vpc["id"]
    assert c.update_instance(inst["id"], {"name": "vm2"}).get_result()["name"] == "vm2"
    assert c.get_instance_initialization(inst["id"]).get_result()["keys"] == []

    nics = c.list_instance_network_interfaces(inst["id"]).get_result()["network_interfaces"]
    assert len(nics) == 1 and nics[0]["subnet"]["id"] == subnet["id"] and nics[0]["primary_ip"]["address"]
    nic = c.get_instance_network_interface(inst["id"], nics[0]["id"]).get_result()
    assert nic["id"] == nics[0]["id"] and nic["name"] == "eth0"

    atts = c.list_instance_volume_attachments(inst["id"]).get_result()["volume_attachments"]
    data = [a for a in atts if a["volume"]["id"] == vol["id"]]
    assert len(data) == 1
    att = c.get_instance_volume_attachment(inst["id"], data[0]["id"]).get_result()
    assert att["name"] == "att" and att["type"] == "data"

    c.create_instance_action(inst["id"], "stop")
    assert c.get_instance(inst["id"]).get_result()["status"] == "stopped"
    c.create_instance_action(inst["id"], "start")
    assert c.get_instance(inst["id"]).get_result()["status"] == "running"

    c.delete_instance(inst["id"])
    assert status(c.get_instance, inst["id"]) == 404


def test_security_groups_and_rules(vpc_client, net):
    c = vpc_client
    vpc, _ = net
    sg = c.create_security_group(vpc={"id": vpc["id"]}, name="web").get_result()
    assert sg["name"] == "web" and sg["vpc"]["id"] == vpc["id"]
    assert sg["id"] in [x["id"] for x in c.list_security_groups(vpc_id=vpc["id"]).get_result()["security_groups"]]
    assert c.get_security_group(sg["id"]).get_result()["id"] == sg["id"]
    assert c.update_security_group(sg["id"], {"name": "web2"}).get_result()["name"] == "web2"

    rule = c.create_security_group_rule(sg["id"], security_group_rule_prototype={
        "direction": "inbound", "protocol": "tcp", "port_min": 443, "port_max": 443,
        "remote": {"cidr_block": "0.0.0.0/0"}}).get_result()
    assert rule["direction"] == "inbound" and rule["port_min"] == 443
    assert rule["id"] in [r["id"] for r in c.list_security_group_rules(sg["id"]).get_result()["rules"]]
    assert c.get_security_group_rule(sg["id"], rule["id"]).get_result()["protocol"] == "tcp"
    upd = c.update_security_group_rule(sg["id"], rule["id"], {"port_min": 8443, "port_max": 8443}).get_result()
    assert upd["port_min"] == 8443
    c.delete_security_group_rule(sg["id"], rule["id"])
    assert status(c.get_security_group_rule, sg["id"], rule["id"]) == 404

    assert c.list_security_group_targets(sg["id"]).get_result()["targets"] == []
    assert status(c.get_security_group_target, sg["id"], "missing") == 404
    c.delete_security_group(sg["id"])
    assert status(c.get_security_group, sg["id"]) == 404


def test_security_group_targets(vpc_client, net):
    c = vpc_client
    vpc, subnet = net
    image = c.list_images().get_result()["images"][0]
    sg = c.create_security_group(vpc={"id": vpc["id"]}, name="app").get_result()
    inst = c.create_instance(instance_prototype={
        "name": "vm", "zone": {"name": "us-south-1"}, "vpc": {"id": vpc["id"]}, "profile": {"name": "bx2-2x8"},
        "image": {"id": image["id"]},
        "primary_network_interface": {"subnet": {"id": subnet["id"]}, "security_groups": [{"id": sg["id"]}]},
    }).get_result()
    nic_id = inst["primary_network_interface"]["id"]
    targets = c.list_security_group_targets(sg["id"]).get_result()["targets"]
    assert [t["id"] for t in targets] == [nic_id]
    assert c.get_security_group_target(sg["id"], nic_id).get_result()["id"] == nic_id
