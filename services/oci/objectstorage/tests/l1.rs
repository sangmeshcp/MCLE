// verifies(L1): GetNamespace, CreateBucket, GetBucket, ListBuckets, UpdateBucket, DeleteBucket, ListRetentionRules, PutObject, GetObject, HeadObject, ListObjects, DeleteObject
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

#[tokio::test]
async fn lifecycle() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_objectstorage::facade(host, &*a)], vec![a])
    })
    .await;
    assert_eq!(
        s.json("GET", "/n/", &[], &Value::Null).await.json(),
        json!("mcle")
    );
    let c = s
        .json(
            "POST",
            "/n/mcle/b/",
            &[],
            &json!({"name": "b", "compartmentId": "ocid1.compartment.oc1..c"}),
        )
        .await;
    assert_eq!(c.status, 200);
    assert!(c.header("etag").is_some());
    assert_eq!(c.json()["namespace"], "mcle");

    assert_eq!(
        s.json("GET", "/n/mcle/b/b/", &[], &Value::Null)
            .await
            .json()["name"],
        "b"
    );
    let l = s
        .json(
            "GET",
            "/n/mcle/b/?compartmentId=ocid1.compartment.oc1..c",
            &[],
            &Value::Null,
        )
        .await
        .json();
    assert_eq!(l.as_array().unwrap().len(), 1);
    let u = s
        .json(
            "POST",
            "/n/mcle/b/b/",
            &[],
            &json!({"freeformTags": {"k": "v"}}),
        )
        .await
        .json();
    assert_eq!(u["freeformTags"], json!({"k": "v"}));
    let r = s
        .json("GET", "/n/mcle/b/b/retentionRules", &[], &Value::Null)
        .await;
    assert_eq!(r.json(), json!({"items": []}));
    let r = s
        .json("GET", "/n/mcle/b/nope/retentionRules", &[], &Value::Null)
        .await;
    assert_eq!(r.status, 404);

    let put = s
        .request(
            "PUT",
            "/n/mcle/b/b/o/dir/a.txt",
            &[("content-type", "text/plain"), ("opc-meta-owner", "me")],
            "hello",
        )
        .await;
    assert_eq!(put.status, 200);
    assert_eq!(
        put.header("opc-content-md5"),
        Some("XUFAKrxLKna5cZ2REBfFkg==")
    );
    let head = s.request("HEAD", "/n/mcle/b/b/o/dir/a.txt", &[], "").await;
    assert_eq!(head.header("content-length"), Some("5"));
    assert_eq!(head.header("opc-meta-owner"), Some("me"));
    let got = s.request("GET", "/n/mcle/b/b/o/dir/a.txt", &[], "").await;
    assert_eq!(got.text(), "hello");
    assert_eq!(got.header("content-type"), Some("text/plain"));
    let listed = s
        .json("GET", "/n/mcle/b/b/o?prefix=dir/", &[], &Value::Null)
        .await
        .json();
    assert_eq!(listed["objects"][0]["name"], "dir/a.txt");
    assert_eq!(listed["objects"][0]["size"], 5);
    let busy = s.json("DELETE", "/n/mcle/b/b/", &[], &Value::Null).await;
    assert_eq!(busy.json()["code"], "BucketNotEmpty");
    assert_eq!(
        s.request("DELETE", "/n/mcle/b/b/o/dir/a.txt", &[], "")
            .await
            .status,
        204
    );
    let gone = s.request("HEAD", "/n/mcle/b/b/o/dir/a.txt", &[], "").await;
    assert_eq!(gone.status, 404);

    assert_eq!(
        s.json("DELETE", "/n/mcle/b/b/", &[], &Value::Null)
            .await
            .status,
        204
    );
    let nf = s.json("GET", "/n/mcle/b/b/", &[], &Value::Null).await;
    assert_eq!(
        (nf.status, nf.json()["code"].clone()),
        (404, json!("BucketNotFound"))
    );
}
