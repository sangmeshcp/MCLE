// verifies(L1): GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs, CreateCluster, ListClusters, GetCluster, UpdateCluster, DeleteCluster, CreateNodePool, ListNodePools, GetNodePool, UpdateNodePool, DeleteNodePool, GetClusterOptions, GetNodePoolOptions, CreateKubeconfig
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20180222{path}"),
        &[("opc-client-info", "mcle-test")],
        &body,
    )
    .await
}

async fn ok(s: &TestServer, method: &str, path: &str, body: Value) -> Value {
    let r = call(s, method, path, body).await;
    assert_eq!(r.status, 200, "{method} {path}: {:?}", r.json());
    r.json()
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

use mcle_cloud_oci::ocid::{Kind, Ocids};
use mcle_sdk::{CloudId, Principal, RequestContext, SandboxId, Scope};

const VCN: &str = "ocid1.vcn.oc1.us-ashburn-1.v";
const SUBNET: &str = "ocid1.subnet.oc1.us-ashburn-1.s";

/// A server whose store already holds the core VCN and subnet resources refer to.
async fn server() -> TestServer {
    TestServer::start(|host| {
        let ctx = RequestContext {
            request_id: "seed".into(),
            sandbox: SandboxId::default_id(),
            cloud: CloudId::OCI,
            service: "core".into(),
            op: "seed".into(),
            principal: Principal::anonymous(),
            scope: Scope::Oci {
                tenancy: T.into(),
                compartment: T.into(),
                region: "us-ashburn-1".into(),
            },
            public_base_url: String::new(),
            protocol: String::new(),
            api_version: None,
        };
        let o = Ocids::new(host);
        for (id, kind) in [
            (VCN, Kind::new("Vcn", "Vcns", "vcnId", "vcn", "AVAILABLE")),
            (
                SUBNET,
                Kind::new("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE"),
            ),
        ] {
            let body = json!({"id": id, "compartmentId": T, "cidrBlock": "10.0.1.0/24"});
            o.create(&ctx, &kind, body.as_object().unwrap().clone())
                .unwrap();
        }
        let a = mcle_cloud_oci::adapter(host);
        (
            vec![mcle_svc_oci_containerengine::facade(host, &*a)],
            vec![a],
        )
    })
    .await
}

#[tokio::test]
async fn clusters_and_node_pools() {
    let s = server().await;
    let opts = ok(&s, "GET", "/clusterOptions/all", Value::Null).await;
    let version = opts["kubernetesVersions"][2].as_str().unwrap().to_string();
    let image =
        ok(&s, "GET", "/nodePoolOptions/all", Value::Null).await["sources"][0]["imageId"].clone();
    assert_eq!(
        call(
            &s,
            "POST",
            "/clusters",
            json!({"compartmentId": T, "name": "c", "vcnId": VCN, "kubernetesVersion": "v1.0"})
        )
        .await
        .status,
        400
    );
    let r = call(
        &s,
        "POST",
        "/clusters",
        json!({"compartmentId": T, "name": "c", "vcnId": VCN, "kubernetesVersion": version,
        "endpointConfig": {"subnetId": SUBNET, "isPublicIpEnabled": true}}),
    )
    .await;
    let wr = r.header("opc-work-request-id").unwrap().to_string();
    let w = ok(&s, "GET", &format!("/workRequests/{wr}"), Value::Null).await;
    assert_eq!(w["resources"][0]["entityType"], "cluster");
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/workRequests/{wr}/errors"),
            Value::Null
        )
        .await,
        json!([])
    );
    assert_eq!(
        ok(&s, "GET", &format!("/workRequests/{wr}/logs"), Value::Null).await,
        json!([])
    );
    let cid = w["resources"][0]["identifier"]
        .as_str()
        .unwrap()
        .to_string();
    let c = ok(&s, "GET", &format!("/clusters/{cid}"), Value::Null).await;
    assert!(c["endpoints"]["publicEndpoint"].is_string());
    assert_eq!(
        c["options"]["kubernetesNetworkConfig"]["podsCidr"],
        "10.244.0.0/16"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/clusters?compartmentId={T}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/clusters/{cid}"),
            json!({"name": "c2"})
        )
        .await["name"],
        "c2"
    );
    let kc = call(
        &s,
        "POST",
        &format!("/clusters/{cid}/kubeconfig/content"),
        json!({"tokenVersion": "2.0.0"}),
    )
    .await;
    assert!(kc.text().contains("generate-token"));

    let pool = ok(&s, "POST", "/nodePools", json!({"compartmentId": T, "clusterId": cid, "name": "p", "nodeShape": "VM.Standard.E4.Flex",
        "nodeSourceDetails": {"sourceType": "IMAGE", "imageId": image},
        "nodeConfigDetails": {"size": 3, "placementConfigs": [{"availabilityDomain": "AD-1", "subnetId": SUBNET}]}})).await;
    let pid = id(&pool);
    assert_eq!(pool["nodes"].as_array().unwrap().len(), 3);
    assert_eq!(pool["kubernetesVersion"], version.as_str());
    assert_eq!(
        call(
            &s,
            "POST",
            "/nodePools",
            json!({"compartmentId": T, "clusterId": "nope", "name": "q"})
        )
        .await
        .status,
        404
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/nodePools?compartmentId={T}&clusterId={cid}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/nodePools/{pid}"),
            json!({"name": "p2"})
        )
        .await["name"],
        "p2"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/nodePools/{pid}"), Value::Null).await["name"],
        "p2"
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/nodePools/{pid}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        ok(&s, "GET", &format!("/nodePools/{pid}"), Value::Null).await["lifecycleState"],
        "DELETED"
    );
    ok(&s, "POST", "/nodePools", json!({"compartmentId": T, "clusterId": cid, "name": "p3", "nodeShape": "VM.Standard.E4.Flex"})).await;
    assert_eq!(
        call(&s, "DELETE", &format!("/clusters/{cid}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/nodePools?compartmentId={T}"),
            Value::Null
        )
        .await,
        json!([])
    );
    assert_eq!(
        ok(&s, "GET", &format!("/clusters/{cid}"), Value::Null).await["lifecycleState"],
        "DELETED"
    );
}
