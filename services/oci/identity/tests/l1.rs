// verifies(L1): ListAvailabilityDomains, ListFaultDomains, ListRegions, GetTenancy, ListRegionSubscriptions, CreateTagNamespace, ListTagNamespaces, GetTagNamespace, UpdateTagNamespace, DeleteTagNamespace, CascadeDeleteTagNamespace, CreateTag, ListTags, GetTag, UpdateTag, DeleteTag, GetTaggingWorkRequest
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("/20160918{path}"), &[], &body)
        .await
}

#[tokio::test]
async fn tenancy_lookups() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_identity::facade(host, &*a)], vec![a])
    })
    .await;
    let ads = call(
        &s,
        "GET",
        &format!("/availabilityDomains?compartmentId={T}"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(ads.as_array().unwrap().len(), 3);
    assert!(ads[0]["name"]
        .as_str()
        .unwrap()
        .ends_with("US-ASHBURN-AD-1"));
    let ad = ads[0]["name"].as_str().unwrap();
    let fds = call(
        &s,
        "GET",
        &format!("/faultDomains?compartmentId={T}&availabilityDomain={ad}"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(fds[2]["name"], "FAULT-DOMAIN-3");
    assert_eq!(fds[0]["availabilityDomain"], ad);
    let regions = call(&s, "GET", "/regions", Value::Null).await.json();
    assert!(regions
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "us-ashburn-1"));
    let t = call(&s, "GET", &format!("/tenancies/{T}"), Value::Null)
        .await
        .json();
    assert_eq!(t["homeRegionKey"], "IAD");
    assert_eq!(
        call(
            &s,
            "GET",
            "/tenancies/ocid1.tenancy.oc1..other",
            Value::Null
        )
        .await
        .status,
        404
    );
    let subs = call(
        &s,
        "GET",
        &format!("/tenancies/{T}/regionSubscriptions"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(subs[0]["isHomeRegion"], true);
    assert_eq!(subs[0]["regionKey"], "IAD");
}

#[tokio::test]
async fn tag_namespaces_and_tags() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_identity::facade(host, &*a)], vec![a])
    })
    .await;
    let ns = call(
        &s,
        "POST",
        "/tagNamespaces",
        json!({"compartmentId": T, "name": "Operations", "description": "ops"}),
    )
    .await;
    assert_eq!(ns.status, 200);
    let ns = ns.json();
    let id = ns["id"].as_str().unwrap();
    assert_eq!(
        call(
            &s,
            "POST",
            "/tagNamespaces",
            json!({"compartmentId": T, "name": "Operations", "description": "x"})
        )
        .await
        .status,
        409
    );
    let l = call(
        &s,
        "GET",
        &format!("/tagNamespaces?compartmentId={T}"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(l.as_array().unwrap().len(), 1);
    assert_eq!(
        call(&s, "GET", &format!("/tagNamespaces/{id}"), Value::Null)
            .await
            .json()["name"],
        "Operations"
    );

    let tag = call(
        &s,
        "POST",
        &format!("/tagNamespaces/{id}/tags"),
        json!({"name": "CostCenter", "description": "cc"}),
    )
    .await
    .json();
    assert_eq!(tag["tagNamespaceName"], "Operations");
    let tags = call(&s, "GET", &format!("/tagNamespaces/{id}/tags"), Value::Null)
        .await
        .json();
    assert_eq!(tags.as_array().unwrap().len(), 1);
    let u = call(
        &s,
        "PUT",
        &format!("/tagNamespaces/{id}/tags/CostCenter"),
        json!({"description": "updated"}),
    )
    .await
    .json();
    assert_eq!(u["description"], "updated");
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("/tagNamespaces/{id}/tags/CostCenter"),
            Value::Null
        )
        .await
        .json()["description"],
        "updated"
    );

    assert_eq!(
        call(&s, "DELETE", &format!("/tagNamespaces/{id}"), Value::Null)
            .await
            .status,
        409
    );
    let d = call(
        &s,
        "DELETE",
        &format!("/tagNamespaces/{id}/tags/CostCenter"),
        Value::Null,
    )
    .await;
    assert_eq!(d.status, 202);
    let wr = d.header("opc-work-request-id").unwrap().to_string();
    let gone = call(
        &s,
        "GET",
        &format!("/tagNamespaces/{id}/tags/CostCenter"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(gone["lifecycleState"], "DELETED");
    assert_eq!(
        call(&s, "GET", &format!("/tagNamespaces/{id}/tags"), Value::Null)
            .await
            .json(),
        json!([])
    );
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("/taggingWorkRequests/{wr}"),
            Value::Null
        )
        .await
        .json()["status"],
        "SUCCEEDED"
    );
    let r = call(
        &s,
        "PUT",
        &format!("/tagNamespaces/{id}"),
        json!({"isRetired": true}),
    )
    .await
    .json();
    assert_eq!(r["isRetired"], true);
    assert_eq!(
        call(&s, "DELETE", &format!("/tagNamespaces/{id}"), Value::Null)
            .await
            .status,
        204
    );

    let ns2 = call(
        &s,
        "POST",
        "/tagNamespaces",
        json!({"compartmentId": T, "name": "Other", "description": "o"}),
    )
    .await
    .json();
    let id2 = ns2["id"].as_str().unwrap();
    call(
        &s,
        "POST",
        &format!("/tagNamespaces/{id2}/tags"),
        json!({"name": "a", "description": "a"}),
    )
    .await;
    let c = call(
        &s,
        "POST",
        &format!("/tagNamespaces/{id2}/actions/cascadeDelete"),
        Value::Null,
    )
    .await;
    assert_eq!(c.status, 202);
    assert_eq!(
        call(&s, "GET", &format!("/tagNamespaces/{id2}"), Value::Null)
            .await
            .json()["lifecycleState"],
        "DELETED"
    );
    let l = call(
        &s,
        "GET",
        &format!("/tagNamespaces?compartmentId={T}"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(l, json!([]));
}
