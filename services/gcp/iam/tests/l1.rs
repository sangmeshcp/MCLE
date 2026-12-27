#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.workloadIdentityPools.create, projects.locations.workloadIdentityPools.get, projects.locations.workloadIdentityPools.list, projects.locations.workloadIdentityPools.patch, projects.locations.workloadIdentityPools.delete, projects.locations.workloadIdentityPools.listAttestationRules
// verifies(L1): projects.locations.workloadIdentityPools.providers.create, projects.locations.workloadIdentityPools.providers.get, projects.locations.workloadIdentityPools.providers.list, projects.locations.workloadIdentityPools.providers.patch, projects.locations.workloadIdentityPools.providers.delete

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const POOLS: &str = "/v1/projects/p/locations/global/workloadIdentityPools";

#[tokio::test]
async fn workload_identity_pools_and_providers() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_iam::facade(host, &*a)], vec![a])
    })
    .await;
    let r = s
        .json(
            "POST",
            &format!("{POOLS}?workloadIdentityPoolId=pool"),
            &[],
            &json!({"displayName": "Pool"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.json());
    let op = r.json();
    assert_eq!(op["done"], true);
    assert!(op["name"]
        .as_str()
        .unwrap()
        .starts_with("projects/p/locations/global/workloadIdentityPools/pool/operations/"));
    assert_eq!(
        op["response"]["@type"],
        "type.googleapis.com/google.iam.v1.WorkloadIdentityPool"
    );
    assert_eq!(
        op["response"]["name"],
        "projects/p/locations/global/workloadIdentityPools/pool"
    );

    let pool = s
        .json("GET", &format!("{POOLS}/pool"), &[], &Value::Null)
        .await
        .json();
    assert_eq!(pool["state"], "ACTIVE");
    assert_eq!(pool["displayName"], "Pool");
    assert!(pool.get("@type").is_none());
    let r = s
        .json(
            "GET",
            &format!("{POOLS}/pool:listAttestationRules"),
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(r.json(), json!({}));
    let r = s
        .json(
            "GET",
            &format!("{POOLS}/nope:listAttestationRules"),
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(r.status, 404);

    let r = s
        .json(
            "PATCH",
            &format!("{POOLS}/pool?updateMask=disabled"),
            &[],
            &json!({"disabled": true}),
        )
        .await;
    assert_eq!(r.json()["response"]["disabled"], true);

    let providers = format!("{POOLS}/pool/providers");
    let r = s
        .json(
            "POST",
            &format!("{providers}?workloadIdentityPoolProviderId=github"),
            &[],
            &json!({"oidc": {"issuerUri": "https://token.actions.githubusercontent.com"},
                    "attributeMapping": {"google.subject": "assertion.sub"}}),
        )
        .await;
    assert_eq!(r.json()["done"], true);
    let p = s
        .json("GET", &format!("{providers}/github"), &[], &Value::Null)
        .await
        .json();
    assert_eq!(p["state"], "ACTIVE");
    assert_eq!(p["attributeMapping"]["google.subject"], "assertion.sub");
    let l = s.json("GET", &providers, &[], &Value::Null).await.json();
    assert_eq!(l["workloadIdentityPoolProviders"][0]["name"], p["name"]);
    s.json(
        "PATCH",
        &format!("{providers}/github?updateMask=displayName"),
        &[],
        &json!({"displayName": "GitHub"}),
    )
    .await;

    let r = s
        .json("DELETE", &format!("{providers}/github"), &[], &Value::Null)
        .await;
    assert_eq!(r.json()["done"], true);
    let gone = s
        .json("GET", &format!("{providers}/github"), &[], &Value::Null)
        .await
        .json();
    assert_eq!(gone["state"], "DELETED");
    let l = s.json("GET", POOLS, &[], &Value::Null).await.json();
    assert_eq!(l["workloadIdentityPools"].as_array().unwrap().len(), 1);
    s.json("DELETE", &format!("{POOLS}/pool"), &[], &Value::Null)
        .await;
}
