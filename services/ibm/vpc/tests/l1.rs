// verifies(L1): list_regions, list_region_zones, list_images, get_image, list_instance_profiles, get_instance_profile, list_volume_profiles, list_load_balancer_profiles
// verifies(L1): list_vpcs, create_vpc, get_vpc, update_vpc, delete_vpc, get_vpc_default_network_acl, get_vpc_default_routing_table, get_vpc_default_security_group
// verifies(L1): list_vpc_address_prefixes, create_vpc_address_prefix, get_vpc_address_prefix, delete_vpc_address_prefix
// verifies(L1): list_vpc_routing_tables, create_vpc_routing_table, get_vpc_routing_table, update_vpc_routing_table, delete_vpc_routing_table
// verifies(L1): list_subnets, create_subnet, get_subnet, update_subnet, delete_subnet, set_subnet_public_gateway, unset_subnet_public_gateway
// verifies(L1): list_security_groups, create_security_group, get_security_group, update_security_group, delete_security_group
// verifies(L1): list_security_group_rules, create_security_group_rule, get_security_group_rule, update_security_group_rule, delete_security_group_rule
// verifies(L1): list_network_acls, create_network_acl, get_network_acl, update_network_acl, delete_network_acl
// verifies(L1): list_network_acl_rules, create_network_acl_rule, get_network_acl_rule, update_network_acl_rule, delete_network_acl_rule
// verifies(L1): list_public_gateways, create_public_gateway, get_public_gateway, update_public_gateway, delete_public_gateway
// verifies(L1): list_floating_ips, create_floating_ip, get_floating_ip, update_floating_ip, delete_floating_ip
// verifies(L1): list_keys, create_key, get_key, update_key, delete_key
// verifies(L1): list_volumes, create_volume, get_volume, update_volume, delete_volume
// verifies(L1): list_instances, create_instance, get_instance, update_instance, delete_instance, get_instance_initialization, create_instance_action
// verifies(L1): list_subnet_reserved_ips, get_subnet_reserved_ip, list_security_group_targets, get_security_group_target
// verifies(L1): list_instance_network_interfaces, get_instance_network_interface, list_instance_volume_attachments, get_instance_volume_attachment
// verifies(L1): list_load_balancers, create_load_balancer, get_load_balancer, update_load_balancer, delete_load_balancer
// verifies(L1): list_load_balancer_pools, create_load_balancer_pool, get_load_balancer_pool, update_load_balancer_pool, delete_load_balancer_pool
// verifies(L1): list_load_balancer_listeners, create_load_balancer_listener, get_load_balancer_listener, update_load_balancer_listener, delete_load_balancer_listener
// verifies(L1): create_subnet_reserved_ip, update_subnet_reserved_ip, delete_subnet_reserved_ip
// verifies(L1): list_load_balancer_pool_members, create_load_balancer_pool_member, get_load_balancer_pool_member, update_load_balancer_pool_member, delete_load_balancer_pool_member
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "us-south.iaas.cloud.ibm.com")];

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_vpc::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/v1{path}?version=2025-01-01&generation=2"),
        H,
        &body,
    )
    .await
}

async fn ok(s: &TestServer, method: &str, path: &str, body: Value) -> Value {
    let r = call(s, method, path, body).await;
    assert!(r.status < 300, "{method} {path}: {} {}", r.status, r.text());
    if r.status == 204 || r.status == 202 && r.text().is_empty() {
        Value::Null
    } else {
        r.json()
    }
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn catalogue() {
    let s = server().await;
    let regions = ok(&s, "GET", "/regions", Value::Null).await;
    assert!(regions["regions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "us-south"));
    let zones = ok(&s, "GET", "/regions/us-south/zones", Value::Null).await;
    assert_eq!(zones["zones"][0]["name"], "us-south-1");
    assert_eq!(
        call(&s, "GET", "/regions/nowhere/zones", Value::Null)
            .await
            .status,
        404
    );
    let images = s
        .json(
            "GET",
            "/v1/images?name=ibm-ubuntu-24-04-minimal-amd64-1",
            H,
            &Value::Null,
        )
        .await
        .json();
    let img = &images["images"][0];
    assert_eq!(images["images"].as_array().unwrap().len(), 1);
    assert_eq!(
        ok(&s, "GET", &format!("/images/{}", id(img)), Value::Null).await["name"],
        img["name"]
    );
    assert!(
        !ok(&s, "GET", "/instance/profiles", Value::Null).await["profiles"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        ok(&s, "GET", "/instance/profiles/bx2-2x8", Value::Null).await["vcpu_count"]["value"],
        2
    );
    assert_eq!(
        call(&s, "GET", "/instance/profiles/zz9", Value::Null)
            .await
            .status,
        404
    );
    assert!(
        ok(&s, "GET", "/volume/profiles", Value::Null).await["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "general-purpose")
    );
    assert!(
        ok(&s, "GET", "/load_balancer/profiles", Value::Null).await["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "network-fixed")
    );
}

#[tokio::test]
async fn vpc_network() {
    let s = server().await;
    let vpc = ok(&s, "POST", "/vpcs", json!({"name": "v1"})).await;
    let v = id(&vpc);
    assert_eq!(vpc["status"], "available");
    assert_eq!(
        call(&s, "POST", "/vpcs", json!({"name": "v1"}))
            .await
            .status,
        409
    );
    assert_eq!(
        ok(&s, "GET", "/vpcs", Value::Null).await["vpcs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(&s, "PATCH", &format!("/vpcs/{v}"), json!({"name": "v2"})).await["name"],
        "v2"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/vpcs/{v}"), Value::Null).await["name"],
        "v2"
    );
    let dacl = ok(
        &s,
        "GET",
        &format!("/vpcs/{v}/default_network_acl"),
        Value::Null,
    )
    .await;
    assert_eq!(dacl["rules"].as_array().unwrap().len(), 2);
    let dsg = ok(
        &s,
        "GET",
        &format!("/vpcs/{v}/default_security_group"),
        Value::Null,
    )
    .await;
    assert_eq!(dsg["rules"].as_array().unwrap().len(), 2);
    let drt = ok(
        &s,
        "GET",
        &format!("/vpcs/{v}/default_routing_table"),
        Value::Null,
    )
    .await;
    assert_eq!(drt["is_default"], true);
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/security_groups/{}", id(&dsg)),
            Value::Null
        )
        .await
        .status,
        409
    );

    let prefixes = ok(
        &s,
        "GET",
        &format!("/vpcs/{v}/address_prefixes"),
        Value::Null,
    )
    .await;
    assert_eq!(prefixes["address_prefixes"].as_array().unwrap().len(), 3);
    let p = ok(
        &s,
        "POST",
        &format!("/vpcs/{v}/address_prefixes"),
        json!({"cidr": "192.168.0.0/24", "zone": {"name": "us-south-2"}}),
    )
    .await;
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/vpcs/{v}/address_prefixes"),
            json!({"cidr": "192.168.0.128/25", "zone": {"name": "us-south-2"}})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/vpcs/{v}/address_prefixes/{}", id(&p)),
            Value::Null
        )
        .await["cidr"],
        "192.168.0.0/24"
    );
    ok(
        &s,
        "DELETE",
        &format!("/vpcs/{v}/address_prefixes/{}", id(&p)),
        Value::Null,
    )
    .await;

    let rt = ok(
        &s,
        "POST",
        &format!("/vpcs/{v}/routing_tables"),
        json!({"name": "rt"}),
    )
    .await;
    let rt_id = id(&rt);
    assert_eq!(rt["lifecycle_state"], "stable");
    assert_eq!(
        ok(&s, "GET", &format!("/vpcs/{v}/routing_tables"), Value::Null).await["routing_tables"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/vpcs/{v}/routing_tables/{rt_id}"),
            json!({"route_internet_ingress": true})
        )
        .await["route_internet_ingress"],
        true
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/vpcs/{v}/routing_tables/{rt_id}"),
            Value::Null
        )
        .await["name"],
        "rt"
    );

    let sub = ok(&s, "POST", "/subnets", json!({"name": "s1", "vpc": {"id": v}, "zone": {"name": "us-south-1"}, "total_ipv4_address_count": 256})).await;
    let sn = id(&sub);
    assert_eq!(sub["ipv4_cidr_block"], "10.240.0.0/24");
    assert_eq!(sub["network_acl"]["id"], dacl["id"]);
    let sub2 = ok(
        &s,
        "POST",
        "/subnets",
        json!({"vpc": {"id": v}, "zone": {"name": "us-south-1"}, "total_ipv4_address_count": 64}),
    )
    .await;
    assert_eq!(sub2["ipv4_cidr_block"], "10.240.1.0/26");
    assert_eq!(
        call(
            &s,
            "POST",
            "/subnets",
            json!({"vpc": {"id": v}, "ipv4_cidr_block": "10.240.0.128/25"})
        )
        .await
        .status,
        409
    );
    ok(
        &s,
        "DELETE",
        &format!("/subnets/{}", id(&sub2)),
        Value::Null,
    )
    .await;
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/subnets/{sn}"),
            json!({"routing_table": {"id": rt_id}})
        )
        .await["routing_table"]["id"],
        rt_id.as_str()
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/vpcs/{v}/routing_tables/{rt_id}"),
            Value::Null
        )
        .await
        .status,
        409
    );
    ok(
        &s,
        "PATCH",
        &format!("/subnets/{sn}"),
        json!({"routing_table": {"id": id(&drt)}}),
    )
    .await;
    ok(
        &s,
        "DELETE",
        &format!("/vpcs/{v}/routing_tables/{rt_id}"),
        Value::Null,
    )
    .await;
    assert_eq!(
        ok(&s, "GET", "/subnets", Value::Null).await["subnets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let pgw = ok(
        &s,
        "POST",
        "/public_gateways",
        json!({"name": "g", "vpc": {"id": v}, "zone": {"name": "us-south-1"}}),
    )
    .await;
    let g = id(&pgw);
    assert!(pgw["floating_ip"]["address"].is_string());
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/public_gateways/{g}"),
            json!({"name": "g2"})
        )
        .await["name"],
        "g2"
    );
    assert_eq!(
        ok(&s, "GET", "/public_gateways", Value::Null).await["public_gateways"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/subnets/{sn}/public_gateway"),
            json!({"id": g})
        )
        .await["id"],
        g.as_str()
    );
    assert_eq!(
        ok(&s, "GET", &format!("/subnets/{sn}"), Value::Null).await["public_gateway"]["id"],
        g.as_str()
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/public_gateways/{g}"), Value::Null)
            .await
            .status,
        409
    );
    ok(
        &s,
        "DELETE",
        &format!("/subnets/{sn}/public_gateway"),
        Value::Null,
    )
    .await;
    assert_eq!(
        ok(&s, "GET", &format!("/public_gateways/{g}"), Value::Null).await["name"],
        "g2"
    );
    ok(&s, "DELETE", &format!("/public_gateways/{g}"), Value::Null).await;
    assert!(
        ok(&s, "GET", "/floating_ips", Value::Null).await["floating_ips"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let sg = ok(
        &s,
        "POST",
        "/security_groups",
        json!({"name": "sg", "vpc": {"id": v}}),
    )
    .await;
    let sgid = id(&sg);
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/security_groups/{sgid}"),
            json!({"name": "sg2"})
        )
        .await["name"],
        "sg2"
    );
    let rule = ok(&s, "POST", &format!("/security_groups/{sgid}/rules"), json!({"direction": "inbound", "protocol": "tcp", "port_min": 22, "port_max": 22, "remote": {"cidr_block": "10.0.0.0/8"}})).await;
    let ru = id(&rule);
    assert_eq!(rule["remote"]["cidr_block"], "10.0.0.0/8");
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/security_groups/{sgid}/rules"),
            json!({"direction": "inbound", "protocol": "tcp", "port_min": 23, "port_max": 22})
        )
        .await
        .status,
        400
    );
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/security_groups/{sgid}/rules/{ru}"),
            json!({"port_max": 23})
        )
        .await["port_max"],
        23
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/security_groups/{sgid}/rules/{ru}"),
            Value::Null
        )
        .await["port_max"],
        23
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/security_groups/{sgid}/rules"),
            Value::Null
        )
        .await["rules"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(&s, "GET", &format!("/security_groups/{sgid}"), Value::Null).await["rules"][0]["id"],
        ru.as_str()
    );
    ok(
        &s,
        "DELETE",
        &format!("/security_groups/{sgid}/rules/{ru}"),
        Value::Null,
    )
    .await;
    assert_eq!(
        ok(&s, "GET", "/security_groups", Value::Null).await["security_groups"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    ok(
        &s,
        "DELETE",
        &format!("/security_groups/{sgid}"),
        Value::Null,
    )
    .await;

    let acl = ok(&s, "POST", "/network_acls", json!({"name": "a", "vpc": {"id": v}, "rules": [
        {"name": "out", "action": "allow", "direction": "outbound", "source": "0.0.0.0/0", "destination": "0.0.0.0/0"}]})).await;
    let a = id(&acl);
    assert_eq!(acl["rules"].as_array().unwrap().len(), 1);
    let first = ok(&s, "POST", &format!("/network_acls/{a}/rules"), json!({"name": "in", "action": "deny", "direction": "inbound",
        "source": "0.0.0.0/0", "destination": "0.0.0.0/0", "protocol": "tcp", "before": {"id": id(&acl["rules"][0])}})).await;
    let rules = ok(&s, "GET", &format!("/network_acls/{a}/rules"), Value::Null).await;
    assert_eq!(rules["rules"][0]["id"], first["id"]);
    assert_eq!(rules["rules"][0]["before"]["id"], acl["rules"][0]["id"]);
    assert_eq!(rules["rules"][0]["destination_port_max"], 65535);
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/network_acls/{a}/rules/{}", id(&first)),
            json!({"action": "allow"})
        )
        .await["action"],
        "allow"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/network_acls/{a}/rules/{}", id(&first)),
            Value::Null
        )
        .await["action"],
        "allow"
    );
    ok(
        &s,
        "DELETE",
        &format!("/network_acls/{a}/rules/{}", id(&first)),
        Value::Null,
    )
    .await;
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/network_acls/{a}"),
            json!({"name": "a2"})
        )
        .await["name"],
        "a2"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/network_acls/{a}"), Value::Null).await["rules"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(&s, "GET", "/network_acls", Value::Null).await["network_acls"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    ok(&s, "DELETE", &format!("/network_acls/{a}"), Value::Null).await;

    assert_eq!(
        call(&s, "DELETE", &format!("/vpcs/{v}"), Value::Null)
            .await
            .status,
        409
    );
    ok(&s, "DELETE", &format!("/subnets/{sn}"), Value::Null).await;
    ok(&s, "DELETE", &format!("/vpcs/{v}"), Value::Null).await;
    assert_eq!(
        call(&s, "GET", &format!("/vpcs/{v}"), Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("/security_groups/{}", id(&dsg)),
            Value::Null
        )
        .await
        .status,
        404
    );
}

const PUB: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGb6g2MCxv0V8m2l9GZ+Y7f2l2kU3G3dXk1oXbq7l9jC mcle";

#[tokio::test]
async fn compute() {
    let s = server().await;
    let key = ok(&s, "POST", "/keys", json!({"name": "k", "public_key": PUB})).await;
    let k = id(&key);
    assert_eq!(key["type"], "ed25519");
    assert!(key["fingerprint"].as_str().unwrap().starts_with("SHA256:"));
    assert_eq!(
        call(
            &s,
            "POST",
            "/keys",
            json!({"name": "k2", "public_key": PUB})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(&s, "PATCH", &format!("/keys/{k}"), json!({"name": "k3"})).await["name"],
        "k3"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/keys/{k}"), Value::Null).await["name"],
        "k3"
    );
    assert_eq!(
        ok(&s, "GET", "/keys", Value::Null).await["keys"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let vol = ok(&s, "POST", "/volumes", json!({"name": "d", "zone": {"name": "us-south-1"}, "profile": {"name": "10iops-tier"}, "capacity": 500})).await;
    let d = id(&vol);
    assert_eq!(vol["iops"], 5000);
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/volumes/{d}"),
            json!({"capacity": 600})
        )
        .await["capacity"],
        600
    );
    assert_eq!(
        ok(&s, "GET", &format!("/volumes/{d}"), Value::Null).await["attachment_state"],
        "unattached"
    );

    let vpc = ok(&s, "POST", "/vpcs", json!({"name": "v"})).await;
    let sub = ok(&s, "POST", "/subnets", json!({"vpc": {"id": id(&vpc)}, "zone": {"name": "us-south-1"}, "total_ipv4_address_count": 256})).await;
    let images = ok(&s, "GET", "/images", Value::Null).await;
    let inst = ok(&s, "POST", "/instances", json!({
        "name": "vsi", "vpc": {"id": id(&vpc)}, "zone": {"name": "us-south-1"}, "profile": {"name": "bx2-2x8"},
        "image": {"id": id(&images["images"][0])}, "keys": [{"id": k}],
        "primary_network_interface": {"subnet": {"id": id(&sub)}},
        "volume_attachments": [{"volume": {"id": d}}],
    })).await;
    let i = id(&inst);
    assert_eq!(inst["status"], "running");
    assert_eq!(
        inst["primary_network_interface"]["primary_ip"]["address"],
        "10.240.0.4"
    );
    assert_eq!(inst["volume_attachments"].as_array().unwrap().len(), 2);
    assert_eq!(
        ok(&s, "GET", &format!("/volumes/{d}"), Value::Null).await["attachment_state"],
        "attached"
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/volumes/{d}"), Value::Null)
            .await
            .status,
        409
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/subnets/{}", id(&sub)), Value::Null)
            .await
            .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/instances/{i}"),
            json!({"name": "vsi2"})
        )
        .await["name"],
        "vsi2"
    );
    assert_eq!(
        ok(&s, "GET", "/instances", Value::Null).await["instances"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/instances/{i}/initialization"),
            Value::Null
        )
        .await["keys"][0]["id"],
        k.as_str()
    );
    assert_eq!(
        ok(
            &s,
            "POST",
            &format!("/instances/{i}/actions"),
            json!({"type": "stop"})
        )
        .await["type"],
        "stop"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/instances/{i}"), Value::Null).await["status"],
        "stopped"
    );
    let nics = ok(
        &s,
        "GET",
        &format!("/instances/{i}/network_interfaces"),
        Value::Null,
    )
    .await;
    let nic = id(&nics["network_interfaces"][0]);
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/instances/{i}/network_interfaces/{nic}"),
            Value::Null
        )
        .await["subnet"]["id"],
        sub["id"]
    );
    let atts = ok(
        &s,
        "GET",
        &format!("/instances/{i}/volume_attachments"),
        Value::Null,
    )
    .await;
    let boot = atts["volume_attachments"][0].clone();
    assert_eq!(boot["type"], "boot");
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/instances/{i}/volume_attachments/{}", id(&boot)),
            Value::Null
        )
        .await["type"],
        "boot"
    );

    let sn = id(&sub);
    let ips = ok(
        &s,
        "GET",
        &format!("/subnets/{sn}/reserved_ips"),
        Value::Null,
    )
    .await;
    let ip = &ips["reserved_ips"][0];
    assert_eq!(ip["target"]["id"], nic.as_str());
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/subnets/{sn}/reserved_ips/{}", id(ip)),
            Value::Null
        )
        .await["address"],
        "10.240.0.4"
    );
    let sg = vpc["default_security_group"]["id"].as_str().unwrap();
    let targets = ok(
        &s,
        "GET",
        &format!("/security_groups/{sg}/targets"),
        Value::Null,
    )
    .await;
    assert_eq!(targets["targets"][0]["id"], nic.as_str());
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/security_groups/{sg}/targets/{nic}"),
            Value::Null
        )
        .await["resource_type"],
        "network_interface"
    );

    let fip = ok(
        &s,
        "POST",
        "/floating_ips",
        json!({"name": "f", "target": {"id": nic}}),
    )
    .await;
    let f = id(&fip);
    assert_eq!(fip["zone"]["name"], "us-south-1");
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/floating_ips/{f}"),
            json!({"name": "f2"})
        )
        .await["name"],
        "f2"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/floating_ips/{f}"), Value::Null).await["target"]["id"],
        nic.as_str()
    );

    ok(&s, "DELETE", &format!("/instances/{i}"), Value::Null).await;
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("/volumes/{}", boot["volume"]["id"].as_str().unwrap()),
            Value::Null
        )
        .await
        .status,
        404
    );
    assert_eq!(
        ok(&s, "GET", &format!("/volumes/{d}"), Value::Null).await["attachment_state"],
        "unattached"
    );
    assert_eq!(
        ok(&s, "GET", "/volumes", Value::Null).await["volumes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    ok(&s, "DELETE", &format!("/volumes/{d}"), Value::Null).await;
    ok(&s, "DELETE", &format!("/floating_ips/{f}"), Value::Null).await;
    ok(&s, "DELETE", &format!("/keys/{k}"), Value::Null).await;
    assert_eq!(
        call(&s, "GET", &format!("/keys/{k}"), Value::Null)
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn load_balancers() {
    let s = server().await;
    let vpc = ok(&s, "POST", "/vpcs", json!({"name": "v"})).await;
    let sub = ok(&s, "POST", "/subnets", json!({"vpc": {"id": id(&vpc)}, "zone": {"name": "us-south-1"}, "total_ipv4_address_count": 256})).await;
    let lb = ok(
        &s,
        "POST",
        "/load_balancers",
        json!({"name": "lb", "is_public": true, "subnets": [{"id": id(&sub)}]}),
    )
    .await;
    let l = id(&lb);
    assert_eq!(lb["provisioning_status"], "active");
    assert!(lb["hostname"]
        .as_str()
        .unwrap()
        .ends_with(".lb.appdomain.cloud"));
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/load_balancers/{l}"),
            json!({"name": "lb2"})
        )
        .await["name"],
        "lb2"
    );
    assert_eq!(
        ok(&s, "GET", "/load_balancers", Value::Null).await["load_balancers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let hm = json!({"delay": 60, "max_retries": 5, "timeout": 30, "type": "http"});
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/load_balancers/{l}/pools"),
            json!({"algorithm": "random", "protocol": "http", "health_monitor": hm})
        )
        .await
        .status,
        400
    );
    let pool = ok(
        &s,
        "POST",
        &format!("/load_balancers/{l}/pools"),
        json!({"name": "p", "algorithm": "round_robin", "protocol": "http", "health_monitor": hm}),
    )
    .await;
    let p = id(&pool);
    assert_eq!(pool["health_monitor"]["url_path"], "/");
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/load_balancers/{l}/pools/{p}"),
            json!({"algorithm": "least_connections"})
        )
        .await["algorithm"],
        "least_connections"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/load_balancers/{l}/pools/{p}"),
            Value::Null
        )
        .await["name"],
        "p"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/load_balancers/{l}/pools"),
            Value::Null
        )
        .await["pools"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let lis = ok(
        &s,
        "POST",
        &format!("/load_balancers/{l}/listeners"),
        json!({"port": 80, "protocol": "http", "default_pool": {"id": p}}),
    )
    .await;
    let li = id(&lis);
    assert_eq!(lis["default_pool"]["name"], "p");
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/load_balancers/{l}/listeners"),
            json!({"port": 80, "protocol": "http"})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/load_balancers/{l}/listeners/{li}"),
            json!({"connection_limit": 100})
        )
        .await["connection_limit"],
        100
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/load_balancers/{l}/listeners/{li}"),
            Value::Null
        )
        .await["port"],
        80
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/load_balancers/{l}/listeners"),
            Value::Null
        )
        .await["listeners"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(&s, "GET", &format!("/load_balancers/{l}"), Value::Null).await["listeners"][0]["id"],
        li.as_str()
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/load_balancers/{l}/pools/{p}"),
            Value::Null
        )
        .await
        .status,
        409
    );
    ok(
        &s,
        "DELETE",
        &format!("/load_balancers/{l}/listeners/{li}"),
        Value::Null,
    )
    .await;
    ok(
        &s,
        "DELETE",
        &format!("/load_balancers/{l}/pools/{p}"),
        Value::Null,
    )
    .await;
    ok(&s, "DELETE", &format!("/load_balancers/{l}"), Value::Null).await;
    assert_eq!(
        call(&s, "GET", &format!("/load_balancers/{l}"), Value::Null)
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn reserved_ips_and_pool_members() {
    let s = server().await;
    let vpc = ok(&s, "POST", "/vpcs", json!({"name": "v"})).await;
    let sub = ok(&s, "POST", "/subnets", json!({"vpc": {"id": id(&vpc)}, "zone": {"name": "us-south-1"}, "total_ipv4_address_count": 256})).await;
    let sid = id(&sub);
    let block = sub["ipv4_cidr_block"].as_str().unwrap().to_string();
    let base = block
        .rsplit_once('.')
        .unwrap()
        .0
        .split('/')
        .next()
        .unwrap()
        .to_string();
    let rips = format!("/subnets/{sid}/reserved_ips");

    let auto = ok(&s, "POST", &rips, json!({"name": "r1"})).await;
    assert_eq!(auto["owner"], "user");
    assert_eq!(auto["auto_delete"], true);
    let fixed = ok(
        &s,
        "POST",
        &rips,
        json!({"address": format!("{base}.50"), "auto_delete": false}),
    )
    .await;
    assert_eq!(fixed["address"], format!("{base}.50"));
    assert_eq!(
        call(&s, "POST", &rips, json!({"address": format!("{base}.50")}))
            .await
            .status,
        409
    );
    assert_eq!(
        call(&s, "POST", &rips, json!({"address": "192.168.0.9"}))
            .await
            .status,
        400
    );
    assert_eq!(
        call(&s, "POST", &rips, json!({"name": "r1"})).await.status,
        409
    );
    let r1 = id(&auto);
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("{rips}/{r1}"),
            json!({"name": "r2", "auto_delete": false})
        )
        .await["name"],
        "r2"
    );
    assert_eq!(
        ok(&s, "GET", &rips, Value::Null).await["reserved_ips"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        ok(&s, "GET", &format!("{rips}/{r1}"), Value::Null).await["name"],
        "r2"
    );
    ok(&s, "DELETE", &format!("{rips}/{r1}"), Value::Null).await;
    assert_eq!(
        call(&s, "DELETE", &format!("{rips}/{r1}"), Value::Null)
            .await
            .status,
        404
    );

    let lb = ok(
        &s,
        "POST",
        "/load_balancers",
        json!({"name": "lb", "subnets": [{"id": sid}]}),
    )
    .await;
    let l = id(&lb);
    let lb_ip = &ok(&s, "GET", &rips, Value::Null).await["reserved_ips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|ip| ip["owner"] == "provider")
        .unwrap()["id"]
        .clone();
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("{rips}/{}", lb_ip.as_str().unwrap()),
            Value::Null
        )
        .await
        .status,
        409
    );
    let pool = ok(
        &s,
        "POST",
        &format!("/load_balancers/{l}/pools"),
        json!({"algorithm": "round_robin", "protocol": "http",
        "health_monitor": {"delay": 5, "max_retries": 2, "timeout": 2, "type": "http"}}),
    )
    .await;
    let members = format!("/load_balancers/{l}/pools/{}/members", id(&pool));
    assert_eq!(
        call(
            &s,
            "POST",
            &members,
            json!({"port": 0, "target": {"address": "10.0.0.1"}})
        )
        .await
        .status,
        400
    );
    let m = ok(
        &s,
        "POST",
        &members,
        json!({"port": 80, "target": {"address": "10.0.0.1"}}),
    )
    .await;
    assert_eq!(m["weight"], 50);
    assert_eq!(
        call(
            &s,
            "POST",
            &members,
            json!({"port": 80, "target": {"address": "10.0.0.1"}})
        )
        .await
        .status,
        409
    );
    let mid = id(&m);
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("{members}/{mid}"),
            json!({"weight": 10})
        )
        .await["weight"],
        10
    );
    assert_eq!(
        ok(&s, "GET", &format!("{members}/{mid}"), Value::Null).await["port"],
        80
    );
    assert_eq!(
        ok(&s, "GET", &members, Value::Null).await["members"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/load_balancers/{l}/pools/{}", id(&pool)),
            Value::Null
        )
        .await["members"][0]["id"],
        mid.as_str()
    );
    ok(&s, "DELETE", &format!("{members}/{mid}"), Value::Null).await;
    assert_eq!(
        call(&s, "GET", &format!("{members}/{mid}"), Value::Null)
            .await
            .status,
        404
    );
}
