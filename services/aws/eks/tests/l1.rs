#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/eks: UpdateClusterConfig, UpdateClusterVersion, ListClusters, DescribeUpdate, ListUpdates, TagResource, UntagResource, ListTagsForResource, ListAccessPolicies
// verifies(L1): aws/eks: UpdateAddon, ListAddons, UpdateAccessEntry, ListAccessEntries, UpdateNodegroupConfig, UpdateNodegroupVersion, ListNodegroups, ListFargateProfiles
// verifies(L1): aws/eks: UpdatePodIdentityAssociation, ListPodIdentityAssociations

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/eks/aws4_request, SignedHeaders=host, Signature=x";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_eks::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> (u16, Value) {
    let h = [
        ("authorization", AUTH),
        ("content-type", "application/json"),
    ];
    let data = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let r = s.request(method, path, &h, data).await;
    (r.status, r.json())
}

async fn ok(s: &TestServer, method: &str, path: &str, body: Value) -> Value {
    let (status, v) = call(s, method, path, body).await;
    assert_eq!(status, 200, "{method} {path}: {v}");
    v
}

#[tokio::test]
async fn updates_lists_and_tags() {
    let s = server().await;
    let c = ok(&s, "POST", "/clusters", json!({"name": "c1", "roleArn": "arn:aws:iam::000000000000:role/r", "resourcesVpcConfig": {"subnetIds": ["subnet-1"]}, "accessConfig": {"authenticationMode": "API"}})).await;
    let arn = c["cluster"]["arn"].as_str().unwrap().to_string();
    assert_eq!(c["cluster"]["status"], "ACTIVE");
    assert_eq!(
        ok(&s, "GET", "/clusters", Value::Null).await["clusters"],
        json!(["c1"])
    );

    let u = ok(
        &s,
        "POST",
        "/clusters/c1/update-config",
        json!({"logging": {"clusterLogging": [{"types": ["api"], "enabled": true}]}}),
    )
    .await;
    let id = u["update"]["id"].as_str().unwrap().to_string();
    let d = ok(
        &s,
        "GET",
        &format!("/clusters/c1/updates/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(d["update"]["status"], "Successful");
    ok(
        &s,
        "POST",
        "/clusters/c1/updates",
        json!({"version": "1.33"}),
    )
    .await;
    assert_eq!(
        ok(&s, "GET", "/clusters/c1/updates", Value::Null).await["updateIds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        ok(&s, "GET", "/clusters/c1", Value::Null).await["cluster"]["version"],
        "1.33"
    );

    let tags = format!("/tags/{}", arn.replace(':', "%3A").replace('/', "%2F"));
    ok(&s, "POST", &tags, json!({"tags": {"a": "1", "b": "2"}})).await;
    ok(&s, "DELETE", &format!("{tags}?tagKeys=a"), Value::Null).await;
    assert_eq!(
        ok(&s, "GET", &tags, Value::Null).await["tags"],
        json!({"b": "2"})
    );
    assert!(
        ok(&s, "GET", "/access-policies", Value::Null).await["accessPolicies"]
            .as_array()
            .unwrap()
            .len()
            >= 4
    );

    ok(
        &s,
        "POST",
        "/clusters/c1/addons",
        json!({"addonName": "vpc-cni"}),
    )
    .await;
    ok(
        &s,
        "POST",
        "/clusters/c1/addons/vpc-cni/update",
        json!({"addonVersion": "v9"}),
    )
    .await;
    assert_eq!(
        ok(&s, "GET", "/clusters/c1/addons/vpc-cni", Value::Null).await["addon"]["addonVersion"],
        "v9"
    );
    assert_eq!(
        ok(&s, "GET", "/clusters/c1/addons", Value::Null).await["addons"],
        json!(["vpc-cni"])
    );

    let principal = "arn:aws:iam::000000000000:role/dev";
    ok(
        &s,
        "POST",
        "/clusters/c1/access-entries",
        json!({"principalArn": principal}),
    )
    .await;
    let enc = principal.replace(':', "%3A").replace('/', "%2F");
    let e = ok(
        &s,
        "POST",
        &format!("/clusters/c1/access-entries/{enc}"),
        json!({"kubernetesGroups": ["dev"]}),
    )
    .await;
    assert_eq!(e["accessEntry"]["kubernetesGroups"], json!(["dev"]));
    assert_eq!(
        ok(&s, "GET", "/clusters/c1/access-entries", Value::Null).await["accessEntries"],
        json!([principal])
    );

    ok(&s, "POST", "/clusters/c1/node-groups", json!({"nodegroupName": "ng", "nodeRole": "arn:aws:iam::000000000000:role/n", "subnets": ["subnet-1"]})).await;
    ok(&s, "POST", "/clusters/c1/node-groups/ng/update-config", json!({"scalingConfig": {"desiredSize": 3, "maxSize": 5}, "labels": {"addOrUpdateLabels": {"x": "y"}}})).await;
    ok(
        &s,
        "POST",
        "/clusters/c1/node-groups/ng/update-version",
        json!({}),
    )
    .await;
    let ng = ok(&s, "GET", "/clusters/c1/node-groups/ng", Value::Null).await;
    assert_eq!(
        ng["nodegroup"]["scalingConfig"],
        json!({"minSize": 1, "maxSize": 5, "desiredSize": 3})
    );
    assert_eq!(ng["nodegroup"]["labels"], json!({"x": "y"}));
    assert_eq!(ng["nodegroup"]["version"], "1.33");
    assert_eq!(
        ok(&s, "GET", "/clusters/c1/node-groups", Value::Null).await["nodegroups"],
        json!(["ng"])
    );
    let (status, _) = call(&s, "DELETE", "/clusters/c1", Value::Null).await;
    assert_eq!(status, 409);

    ok(&s, "POST", "/clusters/c1/fargate-profiles", json!({"fargateProfileName": "fp", "podExecutionRoleArn": "arn:aws:iam::000000000000:role/f"})).await;
    assert_eq!(
        ok(&s, "GET", "/clusters/c1/fargate-profiles", Value::Null).await["fargateProfileNames"],
        json!(["fp"])
    );

    let a = ok(&s, "POST", "/clusters/c1/pod-identity-associations", json!({"namespace": "n", "serviceAccount": "sa", "roleArn": "arn:aws:iam::000000000000:role/a"})).await;
    let aid = a["association"]["associationId"]
        .as_str()
        .unwrap()
        .to_string();
    let u = ok(
        &s,
        "POST",
        &format!("/clusters/c1/pod-identity-associations/{aid}"),
        json!({"roleArn": "arn:aws:iam::000000000000:role/b"}),
    )
    .await;
    assert_eq!(
        u["association"]["roleArn"],
        "arn:aws:iam::000000000000:role/b"
    );
    let l = ok(
        &s,
        "GET",
        "/clusters/c1/pod-identity-associations?namespace=n",
        Value::Null,
    )
    .await;
    assert_eq!(l["associations"][0]["associationId"], aid);
}
