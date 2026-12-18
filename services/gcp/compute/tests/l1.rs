#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): networks.insert, networks.get, networks.delete, networks.list, networks.patch, subnetworks.insert, subnetworks.get, subnetworks.delete, subnetworks.list, subnetworks.patch, subnetworks.expandIpCidrRange, subnetworks.setPrivateIpGoogleAccess, firewalls.insert, firewalls.get, firewalls.delete, firewalls.list, firewalls.patch, firewalls.update, addresses.insert, addresses.get, addresses.delete, addresses.list, addresses.setLabels, globalAddresses.insert, globalAddresses.get, globalAddresses.delete, globalAddresses.list, globalAddresses.setLabels, routers.insert, routers.get, routers.delete, routers.list, routers.patch, routers.update, routers.getRouterStatus, disks.insert, disks.get, disks.delete, disks.list, disks.resize, disks.setLabels, instances.insert, instances.get, instances.delete, instances.list, instances.setLabels, instances.setMetadata, instances.setTags, instances.start, instances.stop, instances.setMachineType, instances.setDeletionProtection, instances.attachDisk, instances.detachDisk, instances.update, instanceTemplates.insert, instanceTemplates.get, instanceTemplates.delete, instanceTemplates.list, images.get, images.getFromFamily, machineTypes.get, zones.get, regions.get, projects.get, globalOperations.get, globalOperations.wait, regionOperations.get, regionOperations.wait, zoneOperations.get, zoneOperations.wait, instanceGroupManagers.insert, instanceGroupManagers.get, instanceGroupManagers.list, instanceGroupManagers.delete

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_compute::facade(host, &*a)], vec![a])
    })
    .await
}

const P: &str = "/compute/v1/projects/p";

async fn call(s: &TestServer, m: &str, path: &str, body: Value) -> Value {
    let url = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("{P}/{path}")
    };
    let r = s.json(m, &url, &[], &body).await;
    assert!(r.status < 300, "{m} {path}: {} {}", r.status, r.json());
    r.json()
}

#[tokio::test]
async fn networks_and_operations() {
    let s = server().await;
    let op = call(
        &s,
        "POST",
        "global/networks",
        json!({"name": "vpc", "autoCreateSubnetworks": false}),
    )
    .await;
    assert_eq!(op["status"], "DONE");
    assert_eq!(op["operationType"], "insert");
    let name = op["name"].as_str().unwrap();
    assert_eq!(
        call(&s, "GET", &format!("global/operations/{name}"), Value::Null).await["status"],
        "DONE"
    );
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("global/operations/{name}/wait"),
            json!({})
        )
        .await["status"],
        "DONE"
    );
    assert_eq!(
        s.json(
            "POST",
            &format!("{P}/global/networks"),
            &[],
            &json!({"name": "vpc"})
        )
        .await
        .status,
        409
    );
    let net = call(&s, "GET", "global/networks/vpc", Value::Null).await;
    assert_eq!(net["routingConfig"]["routingMode"], "REGIONAL");
    call(
        &s,
        "PATCH",
        "global/networks/vpc",
        json!({"routingConfig": {"routingMode": "GLOBAL"}}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", "global/networks", Value::Null).await["items"][0]["routingConfig"]
            ["routingMode"],
        "GLOBAL"
    );

    let op = call(
        &s,
        "POST",
        "regions/us-central1/subnetworks",
        json!({"name": "sub", "network": "global/networks/vpc", "ipCidrRange": "10.2.0.0/16"}),
    )
    .await;
    let rop = op["name"].as_str().unwrap();
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("regions/us-central1/operations/{rop}"),
            Value::Null
        )
        .await["status"],
        "DONE"
    );
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("regions/us-central1/operations/{rop}/wait"),
            json!({})
        )
        .await["status"],
        "DONE"
    );
    let sub = call(
        &s,
        "GET",
        "regions/us-central1/subnetworks/sub",
        Value::Null,
    )
    .await;
    assert_eq!(sub["gatewayAddress"], "10.2.0.1");
    assert_eq!(
        sub["network"],
        "https://www.googleapis.com/compute/v1/projects/p/global/networks/vpc"
    );
    assert_eq!(
        call(&s, "GET", "global/networks/vpc", Value::Null).await["subnetworks"][0],
        sub["selfLink"]
    );
    call(
        &s,
        "POST",
        "regions/us-central1/subnetworks/sub/setPrivateIpGoogleAccess",
        json!({"privateIpGoogleAccess": true}),
    )
    .await;
    call(
        &s,
        "POST",
        "regions/us-central1/subnetworks/sub/expandIpCidrRange",
        json!({"ipCidrRange": "10.2.0.0/15"}),
    )
    .await;
    call(
        &s,
        "PATCH",
        "regions/us-central1/subnetworks/sub",
        json!({"description": "d"}),
    )
    .await;
    let sub =
        call(&s, "GET", "regions/us-central1/subnetworks", Value::Null).await["items"][0].clone();
    assert_eq!(sub["privateIpGoogleAccess"], true);
    assert_eq!(sub["ipCidrRange"], "10.2.0.0/15");
    assert_eq!(
        s.json(
            "DELETE",
            &format!("{P}/global/networks/vpc"),
            &[],
            &Value::Null
        )
        .await
        .status,
        400
    );

    call(&s, "POST", "global/firewalls", json!({"name": "fw", "network": "global/networks/vpc", "allowed": [{"IPProtocol": "tcp", "ports": ["22"]}]})).await;
    assert_eq!(
        call(&s, "GET", "global/firewalls/fw", Value::Null).await["priority"],
        1000
    );
    call(&s, "PATCH", "global/firewalls/fw", json!({"priority": 900})).await;
    call(
        &s,
        "PUT",
        "global/firewalls/fw",
        json!({"name": "fw", "network": "global/networks/vpc", "priority": 800, "allowed": []}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", "global/firewalls", Value::Null).await["items"][0]["priority"],
        800
    );
    call(&s, "DELETE", "global/firewalls/fw", Value::Null).await;

    call(
        &s,
        "POST",
        "regions/us-central1/addresses",
        json!({"name": "ip"}),
    )
    .await;
    let ip = call(&s, "GET", "regions/us-central1/addresses/ip", Value::Null).await;
    assert_eq!(ip["addressType"], "EXTERNAL");
    assert_eq!(ip["status"], "RESERVED");
    call(
        &s,
        "POST",
        "regions/us-central1/addresses/ip/setLabels",
        json!({"labels": {"a": "b"}}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", "regions/us-central1/addresses", Value::Null).await["items"][0]["labels"]
            ["a"],
        "b"
    );
    call(&s, "POST", "global/addresses", json!({"name": "peer", "purpose": "VPC_PEERING", "addressType": "INTERNAL", "prefixLength": 16, "network": "global/networks/vpc"})).await;
    assert_eq!(
        call(&s, "GET", "global/addresses/peer", Value::Null).await["addressType"],
        "INTERNAL"
    );
    call(
        &s,
        "POST",
        "global/addresses/peer/setLabels",
        json!({"labels": {"x": "y"}}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", "global/addresses", Value::Null).await["items"][0]["labels"]["x"],
        "y"
    );
    call(&s, "DELETE", "global/addresses/peer", Value::Null).await;
    call(
        &s,
        "DELETE",
        "regions/us-central1/addresses/ip",
        Value::Null,
    )
    .await;

    call(
        &s,
        "POST",
        "regions/us-central1/routers",
        json!({"name": "rt", "network": "global/networks/vpc"}),
    )
    .await;
    call(
        &s,
        "PATCH",
        "regions/us-central1/routers/rt",
        json!({"nats": [{"name": "nat", "natIpAllocateOption": "AUTO_ONLY"}]}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", "regions/us-central1/routers/rt", Value::Null).await["nats"][0]["name"],
        "nat"
    );
    assert_eq!(
        call(
            &s,
            "GET",
            "regions/us-central1/routers/rt/getRouterStatus",
            Value::Null
        )
        .await["result"]["natStatus"][0]["name"],
        "nat"
    );
    call(
        &s,
        "PUT",
        "regions/us-central1/routers/rt",
        json!({"name": "rt", "network": "global/networks/vpc", "nats": []}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", "regions/us-central1/routers", Value::Null).await["items"][0]["nats"],
        json!([])
    );
    call(&s, "DELETE", "regions/us-central1/routers/rt", Value::Null).await;

    call(
        &s,
        "DELETE",
        "regions/us-central1/subnetworks/sub",
        Value::Null,
    )
    .await;
    call(&s, "DELETE", "global/networks/vpc", Value::Null).await;
    assert_eq!(
        s.json(
            "GET",
            &format!("{P}/global/networks/vpc"),
            &[],
            &Value::Null
        )
        .await
        .status,
        404
    );
}

#[tokio::test]
async fn disks_instances_and_templates() {
    let s = server().await;
    let z = "zones/us-central1-a";
    let img = call(
        &s,
        "GET",
        "/compute/v1/projects/debian-cloud/global/images/family/debian-12",
        Value::Null,
    )
    .await;
    assert_eq!(img["family"], "debian-12");
    assert_eq!(
        call(
            &s,
            "GET",
            "/compute/v1/projects/debian-cloud/global/images/debian-12-v20260101",
            Value::Null
        )
        .await["status"],
        "READY"
    );
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("{z}/machineTypes/e2-standard-4"),
            Value::Null
        )
        .await["guestCpus"],
        4
    );
    assert_eq!(call(&s, "GET", z, Value::Null).await["status"], "UP");
    assert_eq!(
        call(&s, "GET", "regions/us-central1", Value::Null).await["status"],
        "UP"
    );
    assert!(call(&s, "GET", "", Value::Null).await["defaultServiceAccount"].is_string());

    let op = call(
        &s,
        "POST",
        &format!("{z}/disks"),
        json!({"name": "data", "sizeGb": 20}),
    )
    .await;
    let zop = op["name"].as_str().unwrap();
    assert_eq!(
        call(&s, "GET", &format!("{z}/operations/{zop}"), Value::Null).await["status"],
        "DONE"
    );
    assert_eq!(
        call(&s, "POST", &format!("{z}/operations/{zop}/wait"), json!({})).await["status"],
        "DONE"
    );
    assert_eq!(
        call(&s, "GET", &format!("{z}/disks/data"), Value::Null).await["sizeGb"],
        "20"
    );
    call(
        &s,
        "POST",
        &format!("{z}/disks/data/resize"),
        json!({"sizeGb": "30"}),
    )
    .await;
    call(
        &s,
        "POST",
        &format!("{z}/disks/data/setLabels"),
        json!({"labels": {"a": "b"}}),
    )
    .await;
    let d = call(&s, "GET", &format!("{z}/disks"), Value::Null).await["items"][0].clone();
    assert_eq!(d["sizeGb"], "30");
    assert_eq!(d["labels"]["a"], "b");

    call(&s, "POST", &format!("{z}/instances"), json!({
        "name": "vm", "machineType": format!("{z}/machineTypes/e2-micro"),
        "disks": [{"boot": true, "initializeParams": {"sourceImage": "debian-cloud/debian-12"}}],
        "networkInterfaces": [{"network": "global/networks/default", "accessConfigs": [{}]}],
    })).await;
    let vm = call(&s, "GET", &format!("{z}/instances/vm"), Value::Null).await;
    assert_eq!(vm["status"], "RUNNING");
    assert!(vm["networkInterfaces"][0]["accessConfigs"][0]["natIP"].is_string());
    let boot = vm["disks"][0]["source"].as_str().unwrap();
    assert!(boot.ends_with("/zones/us-central1-a/disks/vm"));
    assert_eq!(
        call(&s, "GET", &format!("{z}/disks/vm"), Value::Null).await["sizeGb"],
        "10"
    );
    let i = format!("{z}/instances/vm");
    call(
        &s,
        "POST",
        &format!("{i}/setLabels"),
        json!({"labels": {"env": "dev"}}),
    )
    .await;
    call(
        &s,
        "POST",
        &format!("{i}/setMetadata"),
        json!({"items": [{"key": "k", "value": "v"}]}),
    )
    .await;
    call(
        &s,
        "POST",
        &format!("{i}/setTags"),
        json!({"items": ["web"]}),
    )
    .await;
    call(&s, "POST", &format!("{i}/stop"), json!({})).await;
    assert_eq!(
        call(&s, "GET", &i, Value::Null).await["status"],
        "TERMINATED"
    );
    call(
        &s,
        "POST",
        &format!("{i}/setMachineType"),
        json!({"machineType": "zones/us-central1-a/machineTypes/e2-small"}),
    )
    .await;
    call(&s, "POST", &format!("{i}/start"), json!({})).await;
    call(
        &s,
        "POST",
        &format!("{i}/attachDisk"),
        json!({"source": "zones/us-central1-a/disks/data"}),
    )
    .await;
    let vm = call(&s, "GET", &i, Value::Null).await;
    assert_eq!(vm["disks"].as_array().unwrap().len(), 2);
    assert_eq!(vm["metadata"]["items"][0]["key"], "k");
    assert_eq!(vm["tags"]["items"][0], "web");
    assert!(vm["machineType"].as_str().unwrap().ends_with("e2-small"));
    call(
        &s,
        "POST",
        &format!("{i}/detachDisk?deviceName=data"),
        json!({}),
    )
    .await;
    call(
        &s,
        "PUT",
        &i,
        json!({"name": "vm", "description": "updated"}),
    )
    .await;
    call(
        &s,
        "POST",
        &format!("{i}/setDeletionProtection?deletionProtection=true"),
        json!({}),
    )
    .await;
    assert_eq!(
        s.json("DELETE", &format!("{P}/{i}"), &[], &Value::Null)
            .await
            .status,
        400
    );
    call(
        &s,
        "POST",
        &format!("{i}/setDeletionProtection?deletionProtection=false"),
        json!({}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", &format!("{z}/instances"), Value::Null).await["items"][0]["description"],
        "updated"
    );
    call(&s, "DELETE", &i, Value::Null).await;
    assert_eq!(
        s.json("GET", &format!("{P}/{z}/disks/vm"), &[], &Value::Null)
            .await
            .status,
        404
    );
    call(&s, "DELETE", &format!("{z}/disks/data"), Value::Null).await;

    call(
        &s,
        "POST",
        "global/instanceTemplates",
        json!({"name": "tpl", "properties": {"machineType": "e2-micro"}}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", "global/instanceTemplates/tpl", Value::Null).await["properties"]
            ["machineType"],
        "e2-micro"
    );
    assert_eq!(
        call(&s, "GET", "global/instanceTemplates", Value::Null).await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    call(&s, "DELETE", "global/instanceTemplates/tpl", Value::Null).await;
}

#[tokio::test]
async fn get_by_numeric_id() {
    let s = server().await;
    call(
        &s,
        "POST",
        "global/instanceTemplates",
        json!({"name": "tpl", "properties": {}}),
    )
    .await;
    let id = call(&s, "GET", "global/instanceTemplates/tpl", Value::Null).await["id"].clone();
    let by_id = call(
        &s,
        "GET",
        &format!("global/instanceTemplates/{}", id.as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(by_id["name"], "tpl");
    call(
        &s,
        "DELETE",
        &format!("global/instanceTemplates/{}", id.as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(
        s.json(
            "GET",
            &format!("{P}/global/instanceTemplates/tpl"),
            &[],
            &Value::Null
        )
        .await
        .status,
        404
    );
}

#[tokio::test]
async fn instance_group_managers() {
    let s = server().await;
    let z = "zones/us-central1-a";
    call(
        &s,
        "POST",
        "global/instanceTemplates",
        json!({"name": "t", "properties": {"machineType": "e2-medium"}}),
    )
    .await;
    call(
        &s,
        "POST",
        &format!("{z}/instanceGroupManagers"),
        json!({"name": "igm", "targetSize": 2, "instanceTemplate": "global/instanceTemplates/t"}),
    )
    .await;
    let igm = call(
        &s,
        "GET",
        &format!("{z}/instanceGroupManagers/igm"),
        Value::Null,
    )
    .await;
    assert_eq!(igm["targetSize"], 2);
    assert!(igm["instanceGroup"]
        .as_str()
        .unwrap()
        .ends_with("/zones/us-central1-a/instanceGroups/igm"));
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("{z}/instanceGroupManagers"),
            Value::Null
        )
        .await["items"][0]["name"],
        "igm"
    );
    call(
        &s,
        "DELETE",
        &format!("{z}/instanceGroupManagers/igm"),
        Value::Null,
    )
    .await;
    assert_eq!(
        s.json(
            "GET",
            &format!("{P}/{z}/instanceGroupManagers/igm"),
            &[],
            &Value::Null
        )
        .await
        .status,
        404
    );
}
