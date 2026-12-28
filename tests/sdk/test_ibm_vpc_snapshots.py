# verifies(L2): ibm/vpc: create_snapshot, list_snapshots, get_snapshot, update_snapshot, delete_snapshot
# verifies(L2): ibm/vpc: create_flow_log_collector, list_flow_log_collectors, get_flow_log_collector, update_flow_log_collector, delete_flow_log_collector
# verifies(L2): ibm/vpc: create_instance_template, list_instance_templates, get_instance_template, update_instance_template, delete_instance_template
# verifies(L2): ibm/vpc: create_instance_volume_attachment, update_instance_volume_attachment, delete_instance_volume_attachment
from ibm_vpc import VpcV1

from test_ibm_users_roles import client, enforcing, status, world  # noqa: F401  (fixture)

HOST = "us-south.iaas.cloud.ibm.com"


def vpc_client(world, headers):  # noqa: F811
    c = client(VpcV1, world, HOST, headers)
    c.set_service_url(f"{world.url}/v1")
    return c


def test_snapshots_templates_flow_logs_and_attachments(world):  # noqa: F811
    v = vpc_client(world, world.admin)
    zone = {"name": "us-south-1"}
    vpc = v.create_vpc(name="net").get_result()
    subnet = v.create_subnet({"name": "sub", "vpc": {"id": vpc["id"]}, "zone": zone,
                              "total_ipv4_address_count": 16}).get_result()
    image = v.list_images().get_result()["images"][0]["id"]
    nic = {"subnet": {"id": subnet["id"]}}

    template = v.create_instance_template({
        "name": "tmpl", "profile": {"name": "bx2-2x8"}, "zone": zone, "image": {"id": image},
        "vpc": {"id": vpc["id"]}, "primary_network_interface": nic}).get_result()
    assert [t["name"] for t in v.list_instance_templates().get_result()["templates"]] == ["tmpl"]
    v.update_instance_template(template["id"], {"name": "tmpl2"})
    assert v.get_instance_template(template["id"]).get_result()["name"] == "tmpl2"
    vsi = v.create_instance({"name": "vsi", "source_template": {"id": template["id"]}}).get_result()
    assert vsi["zone"]["name"] == "us-south-1" and vsi["profile"]["name"] == "bx2-2x8"

    volume = v.create_volume({"name": "data", "profile": {"name": "general-purpose"}, "zone": zone,
                              "capacity": 50}).get_result()
    att = v.create_instance_volume_attachment(vsi["id"], {"id": volume["id"]}, name="d1").get_result()
    assert att["status"] == "attached"
    assert status(v.delete_volume, volume["id"]) == 409
    v.update_instance_volume_attachment(vsi["id"], att["id"], {"name": "d2"})
    assert v.get_instance_volume_attachment(vsi["id"], att["id"]).get_result()["name"] == "d2"

    snap = v.create_snapshot({"name": "snap", "source_volume": {"id": volume["id"]}}).get_result()
    assert snap["size"] == 50 and snap["lifecycle_state"] == "stable" and not snap["bootable"]
    v.update_snapshot(snap["id"], {"name": "snap2"})
    assert [s["name"] for s in v.list_snapshots().get_result()["snapshots"]] == ["snap2"]
    small = {"name": "r", "profile": {"name": "general-purpose"}, "zone": zone,
             "source_snapshot": {"id": snap["id"]}, "capacity": 20}
    assert status(v.create_volume, small) == 400
    restored = v.create_volume({**small, "capacity": 60}).get_result()
    assert restored["source_snapshot"]["id"] == snap["id"]

    flow = v.create_flow_log_collector({"name": "logs-bucket"}, {"id": subnet["id"]}, name="flow").get_result()
    assert flow["active"] and flow["vpc"]["id"] == vpc["id"]
    v.update_flow_log_collector(flow["id"], {"active": False})
    assert not v.get_flow_log_collector(flow["id"]).get_result()["active"]
    assert len(v.list_flow_log_collectors().get_result()["flow_log_collectors"]) == 1
    assert status(v.create_flow_log_collector, {"name": "b"}, {"id": "nothing"}) == 404

    other = vpc_client(world, world.user)
    with enforcing(world.url):
        assert status(other.delete_snapshot, snap["id"]) == 403
        assert status(other.delete_flow_log_collector, flow["id"]) == 403
        assert status(other.delete_instance_template, template["id"]) == 403
        assert status(other.delete_instance_volume_attachment, vsi["id"], att["id"]) == 403

    v.delete_instance_volume_attachment(vsi["id"], att["id"])
    boot = v.get_instance(vsi["id"]).get_result()["boot_volume_attachment"]["id"]
    assert status(v.delete_instance_volume_attachment, vsi["id"], boot) == 409
    v.delete_volume(volume["id"])
    assert v.get_snapshot(snap["id"]).get_result()["name"] == "snap2"
    v.delete_snapshot(snap["id"])
    v.delete_flow_log_collector(flow["id"])
    v.delete_instance_template(template["id"])
