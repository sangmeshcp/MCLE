// verifies(L1): list_worker_pools, set_worker_pool_operating_system
#![allow(clippy::unwrap_used)]

use mcle_cloud_ibm::records::NS;
use mcle_sdk::{SandboxId, Store};
use mcle_testkit::TestServer;
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "containers.cloud.ibm.com")];

#[tokio::test]
async fn pools_are_listed_and_keep_their_operating_system() {
    let s = TestServer::start(|host| {
        let subnet = json!({"id": "s-1", "vpc": {"id": "v-1"}, "zone": {"name": "us-south-1"}});
        Store::new(host.state.clone(), NS)
            .put(&SandboxId::default(), "vpc.subnet/s-1", &subnet)
            .unwrap();
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_containers::facade(host, &*a)], vec![a])
    })
    .await;
    let made = s
        .json(
            "POST",
            "/global/v2/vpc/createCluster",
            H,
            &json!({"name": "c1", "provider": "vpc-gen2", "workerPool": {
                "flavor": "bx2.4x16", "workerCount": 1, "vpcID": "v-1",
                "zones": [{"id": "us-south-1", "subnetID": "s-1"}]}}),
        )
        .await
        .json();
    let id = made["clusterID"].as_str().unwrap();
    let list = format!("/global/v2/vpc/getWorkerPools?cluster={id}");
    let pools = s.json("GET", &list, H, &Value::Null).await.json();
    assert_eq!(pools[0]["poolName"], "default");

    let set = json!({"cluster": id, "workerpool": "default", "operatingSystem": "UBUNTU_22_64"});
    let path = "/global/v2/setWorkerPoolOperatingSystem";
    assert_eq!(s.json("POST", path, H, &set).await.status, 202);
    let pools = s.json("GET", &list, H, &Value::Null).await.json();
    assert_eq!(pools[0]["operatingSystem"], "UBUNTU_22_64");
}
