// verifies(L1): list_buckets, list_buckets_extended, create_bucket, head_bucket, list_objects, delete_bucket
// verifies(L1): get_bucket_versioning, put_bucket_versioning, get_bucket_lifecycle_configuration
// verifies(L1): put_bucket_lifecycle_configuration, delete_bucket_lifecycle
// verifies(L1): get_bucket_protection_configuration, put_bucket_protection_configuration
// verifies(L1): get_object_lock_configuration, put_object_lock_configuration
// verifies(L1): put_object, get_object, head_object, delete_object, list_object_versions
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_cloud_ibm::records::{NS, RESOURCE_INSTANCE};
use mcle_sdk::{SandboxId, Store};
use mcle_testkit::{TestResponse, TestServer};
use serde_json::json;

const GUID: &str = "0f1e2d3c-0000-4000-8000-00000000c05e";
const CRN: &str = "crn:v1:bluemix:public:cloud-object-storage:global:a/acc:0f1e2d3c-0000-4000-8000-00000000c05e::";

async fn call(s: &TestServer, method: &str, path: &str, body: &str) -> TestResponse {
    let h = [
        ("host", "s3.us-south.cloud-object-storage.appdomain.cloud"),
        ("ibm-service-instance-id", CRN),
        ("content-type", "application/xml"),
    ];
    s.request(method, path, &h, body.to_string()).await
}

#[tokio::test]
async fn buckets() {
    let s = TestServer::start(|host| {
        let instance = json!({"guid": GUID, "crn": CRN, "resource_id": "cloud-object-storage", "state": "active"});
        Store::new(host.state.clone(), NS)
            .put(&SandboxId::default(), &format!("{}/{GUID}", RESOURCE_INSTANCE.key), &instance)
            .unwrap();
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_cos::facade(host, &*a)], vec![a])
    })
    .await;
    let loc = |c: &str| {
        format!("<CreateBucketConfiguration><LocationConstraint>{c}</LocationConstraint></CreateBucketConfiguration>")
    };
    assert_eq!(call(&s, "PUT", "/Bad_Name", "").await.status, 400);
    let r = call(&s, "PUT", "/bk1", &loc("us-south-gold")).await;
    assert_eq!(r.status, 400);
    assert!(
        r.text().contains("<Code>InvalidLocationConstraint</Code>"),
        "{}",
        r.text()
    );
    assert_eq!(
        call(&s, "PUT", "/bk1", &loc("us-south-smart")).await.status,
        200
    );
    assert_eq!(call(&s, "PUT", "/bk1", "").await.status, 409);
    assert_eq!(call(&s, "HEAD", "/bk1", "").await.status, 200);
    assert_eq!(call(&s, "HEAD", "/nope", "").await.status, 404);
    let ext = call(&s, "GET", "/?extended", "").await.text();
    assert!(
        ext.contains("<Name>bk1</Name>")
            && ext.contains("<LocationConstraint>us-south-smart</LocationConstraint>")
    );
    assert!(!call(&s, "GET", "/", "")
        .await
        .text()
        .contains("LocationConstraint"));
    assert!(call(&s, "GET", "/bk1", "")
        .await
        .text()
        .contains("<ListBucketResult"));

    assert!(!call(&s, "GET", "/bk1?versioning", "")
        .await
        .text()
        .contains("Status"));
    let v = "<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>";
    assert_eq!(call(&s, "PUT", "/bk1?versioning", v).await.status, 200);
    assert!(call(&s, "GET", "/bk1?versioning", "")
        .await
        .text()
        .contains("<Status>Enabled</Status>"));

    let r = call(&s, "GET", "/bk1?lifecycle", "").await;
    assert_eq!(r.status, 404);
    assert!(r.text().contains("NoSuchLifecycleConfiguration"));
    let lc = "<LifecycleConfiguration><Rule><ID>e</ID><Status>Enabled</Status><Filter><Prefix></Prefix></Filter><Expiration><Days>30</Days></Expiration></Rule></LifecycleConfiguration>";
    assert_eq!(call(&s, "PUT", "/bk1?lifecycle", lc).await.status, 200);
    assert!(call(&s, "GET", "/bk1?lifecycle", "")
        .await
        .text()
        .contains("<Days>30</Days>"));
    assert_eq!(call(&s, "DELETE", "/bk1?lifecycle", "").await.status, 204);
    assert_eq!(call(&s, "GET", "/bk1?lifecycle", "").await.status, 404);

    let p = |min: u32, def: u32, max: u32| {
        format!("<ProtectionConfiguration><Status>Retention</Status><MinimumRetention><Days>{min}</Days></MinimumRetention><DefaultRetention><Days>{def}</Days></DefaultRetention><MaximumRetention><Days>{max}</Days></MaximumRetention></ProtectionConfiguration>")
    };
    assert_eq!(
        call(&s, "PUT", "/bk1?protection", &p(5, 1, 9)).await.status,
        400
    );
    assert_eq!(
        call(&s, "PUT", "/bk1?protection", &p(1, 5, 9)).await.status,
        200
    );
    assert!(call(&s, "GET", "/bk1?protection", "")
        .await
        .text()
        .contains("<Status>COMPLIANCE</Status>"));

    assert_eq!(call(&s, "GET", "/bk1?object-lock", "").await.status, 404);
    let ol = "<ObjectLockConfiguration><ObjectLockEnabled>Enabled</ObjectLockEnabled></ObjectLockConfiguration>";
    assert_eq!(call(&s, "PUT", "/bk1?object-lock", ol).await.status, 200);
    assert!(call(&s, "GET", "/bk1?object-lock", "")
        .await
        .text()
        .contains("Enabled"));
    let suspend = "<VersioningConfiguration><Status>Suspended</Status></VersioningConfiguration>";
    assert_eq!(
        call(&s, "PUT", "/bk1?versioning", suspend).await.status,
        409
    );

    assert_eq!(
        call(&s, "PUT", "/bk1/dir/a.bin", "\u{1}not json or xml")
            .await
            .status,
        200
    );
    let h = call(&s, "HEAD", "/bk1/dir/a.bin", "").await;
    assert_eq!(h.status, 200);
    assert!(h.header("etag").is_some() && h.header("x-amz-version-id").is_some());
    assert_eq!(
        call(&s, "GET", "/bk1/dir/a.bin", "").await.text(),
        "\u{1}not json or xml"
    );
    assert!(call(&s, "GET", "/bk1?prefix=dir/", "")
        .await
        .text()
        .contains("<Key>dir/a.bin</Key>"));
    assert!(call(&s, "GET", "/bk1?versions", "")
        .await
        .text()
        .contains("<VersionId>"));
    assert_eq!(call(&s, "DELETE", "/bk1", "").await.status, 409);
    let version = h.header("x-amz-version-id").unwrap().to_string();
    let marker = call(&s, "DELETE", "/bk1/dir/a.bin", "").await;
    assert_eq!(marker.status, 204);
    assert_eq!(call(&s, "GET", "/bk1/dir/a.bin", "").await.status, 404);
    // The bucket is versioned: the old version and the delete marker keep it non-empty.
    assert_eq!(call(&s, "DELETE", "/bk1", "").await.status, 409);
    for v in [
        version,
        marker.header("x-amz-version-id").unwrap().to_string(),
    ] {
        let path = format!("/bk1/dir/a.bin?versionId={v}");
        assert_eq!(call(&s, "DELETE", &path, "").await.status, 204);
    }
    assert_eq!(call(&s, "DELETE", "/bk1", "").await.status, 204);
    assert_eq!(call(&s, "DELETE", "/bk1", "").await.status, 404);
}
