#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/organizations: CreateOrganization, ListRoots, CreateOrganizationalUnit, CreatePolicy, ListPolicies, ListOrganizationalUnitsForParent

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};
use std::sync::Arc;

async fn call(s: &TestServer, op: &str, body: Value) -> TestResponse {
    let target = format!("AWSOrganizationsV20161128.{op}");
    let h = [
        ("x-amz-target", target.as_str()),
        ("content-type", "application/x-amz-json-1.1"),
    ];
    s.request("POST", "/", &h, body.to_string()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_writes_are_not_lost() {
    let s = Arc::new(
        TestServer::start(|host| {
            let a = mcle_cloud_aws::adapter(host);
            (vec![mcle_svc_aws_organizations::facade(host, &*a)], vec![a])
        })
        .await,
    );
    assert_eq!(
        call(&s, "CreateOrganization", json!({"FeatureSet": "ALL"}))
            .await
            .status,
        200
    );
    let root = call(&s, "ListRoots", json!({})).await.json()["Roots"][0]["Id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut tasks = Vec::new();
    for i in 0..16 {
        let (s1, root) = (s.clone(), root.clone());
        tasks.push(tokio::spawn(async move {
            call(
                &s1,
                "CreateOrganizationalUnit",
                json!({"ParentId": root, "Name": format!("ou-{i}")}),
            )
            .await
            .status
        }));
        let s2 = s.clone();
        tasks.push(tokio::spawn(async move {
            call(
                &s2,
                "CreatePolicy",
                json!({"Name": format!("p-{i}"), "Type": "SERVICE_CONTROL_POLICY",
                       "Content": "{\"Version\":\"2012-10-17\",\"Statement\":[]}"}),
            )
            .await
            .status
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), 200);
    }

    let ous = call(
        &s,
        "ListOrganizationalUnitsForParent",
        json!({"ParentId": root}),
    )
    .await
    .json();
    assert_eq!(ous["OrganizationalUnits"].as_array().unwrap().len(), 16);
    let policies = call(
        &s,
        "ListPolicies",
        json!({"Filter": "SERVICE_CONTROL_POLICY"}),
    )
    .await
    .json();
    // The built-in FullAWSAccess policy plus the sixteen created above.
    assert_eq!(policies["Policies"].as_array().unwrap().len(), 17);
}
