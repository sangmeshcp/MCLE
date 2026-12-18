#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/blob: BlockBlob_Upload, Blob_GetProperties, Blob_Download, Blob_Delete, Blob_SetMetadata, Blob_SetHTTPHeaders, Blob_SetTier

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{Host, SandboxId};
use mcle_testkit::{TestResponse, TestServer};
use serde_json::json;
use std::sync::{Arc, Mutex};

const HOST: &str = "acct1.blob.core.windows.net";
const ACCT: &str = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg/providers/Microsoft.Storage/storageAccounts/acct1";

async fn server() -> (TestServer, Host) {
    let slot = Arc::new(Mutex::new(None));
    let keep = slot.clone();
    let s = TestServer::start(move |host| {
        *keep.lock().unwrap() = Some(host.clone());
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_blob::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let host = slot.lock().unwrap().take().unwrap();
    (s, host)
}

/// The container record the `storage` service keeps for `PUT …/blobServices/default/containers/data`.
fn seed_container(host: &Host) {
    let id = format!("{ACCT}/blobServices/default/containers/data").to_ascii_lowercase();
    let t = CrudTarget {
        id,
        name: "data".into(),
        parent: ACCT.to_ascii_lowercase(),
    };
    CrudEngine::new(host)
        .create(&SandboxId::default(), "container", &t, json!({}))
        .unwrap();
}

async fn blob(
    s: &TestServer,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &'static [u8],
) -> TestResponse {
    let mut h = vec![
        ("host", HOST),
        ("x-ms-version", "2025-11-05"),
        ("authorization", "Bearer x"),
    ];
    h.extend_from_slice(headers);
    s.request(method, path, &h, body).await
}

fn header<'a>(r: &'a TestResponse, name: &str) -> Option<&'a str> {
    r.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn upload_read_update_delete() {
    let (s, host) = server().await;
    let r = blob(
        &s,
        "PUT",
        "/data/a.txt",
        &[("x-ms-blob-type", "BlockBlob")],
        b"hi",
    )
    .await;
    assert_eq!(r.status, 404, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(header(&r, "x-ms-error-code"), Some("ContainerNotFound"));

    seed_container(&host);

    let r = blob(
        &s,
        "PUT",
        "/data/dir/a.txt",
        &[
            ("x-ms-blob-type", "BlockBlob"),
            ("x-ms-blob-content-type", "text/plain"),
            ("x-ms-meta-owner", "me"),
        ],
        b"hello",
    )
    .await;
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(header(&r, "content-md5"), Some("XUFAKrxLKna5cZ2REBfFkg=="));

    let r = blob(&s, "HEAD", "/data/dir/a.txt", &[], b"").await;
    assert_eq!(r.status, 200);
    assert_eq!(header(&r, "content-length"), Some("5"));
    assert_eq!(header(&r, "content-type"), Some("text/plain"));
    assert_eq!(header(&r, "x-ms-meta-owner"), Some("me"));
    assert_eq!(header(&r, "x-ms-access-tier-inferred"), Some("true"));
    assert!(header(&r, "last-modified").unwrap().ends_with("GMT"));

    let r = blob(&s, "GET", "/data/dir/a.txt", &[], b"").await;
    assert_eq!(&r.body[..], b"hello");

    let p = "/data/dir/a.txt?comp=";
    let r = blob(
        &s,
        "PUT",
        &format!("{p}metadata"),
        &[("x-ms-meta-team", "x")],
        b"",
    )
    .await;
    assert_eq!(r.status, 200);
    let h = [("x-ms-blob-content-type", "application/json")];
    assert_eq!(
        blob(&s, "PUT", &format!("{p}properties"), &h, b"")
            .await
            .status,
        200
    );
    let r = blob(
        &s,
        "PUT",
        &format!("{p}tier"),
        &[("x-ms-access-tier", "Cool")],
        b"",
    )
    .await;
    assert_eq!(r.status, 200);
    let r = blob(
        &s,
        "PUT",
        &format!("{p}tier"),
        &[("x-ms-access-tier", "Warm")],
        b"",
    )
    .await;
    assert_eq!(r.status, 400);
    let r = blob(&s, "HEAD", "/data/dir/a.txt", &[], b"").await;
    assert_eq!(header(&r, "x-ms-meta-team"), Some("x"));
    assert_eq!(header(&r, "x-ms-meta-owner"), None);
    assert_eq!(header(&r, "content-type"), Some("application/json"));
    assert_eq!(header(&r, "content-md5"), None);
    assert_eq!(header(&r, "x-ms-access-tier"), Some("Cool"));

    assert_eq!(
        blob(&s, "DELETE", "/data/dir/a.txt", &[], b"").await.status,
        202
    );
    let r = blob(&s, "GET", "/data/dir/a.txt", &[], b"").await;
    assert_eq!(r.status, 404);
    assert!(String::from_utf8_lossy(&r.body).contains("<Code>BlobNotFound</Code>"));
}

// verifies(L1): azure/blob: Service_GetProperties, Service_SetProperties
#[tokio::test]
async fn service_properties() {
    let (s, host) = server().await;
    let path = "/?restype=service&comp=properties";
    let r = blob(&s, "GET", path, &[], b"").await;
    assert_eq!(r.status, 404);
    assert_eq!(header(&r, "x-ms-error-code"), Some("ResourceNotFound"));

    let t = CrudTarget {
        id: ACCT.to_ascii_lowercase(),
        name: "acct1".into(),
        parent: "/subscriptions/00000000-0000-0000-0000-000000000000/resourcegroups/rg/".into(),
    };
    CrudEngine::new(&host)
        .create(&SandboxId::default(), "account", &t, json!({}))
        .unwrap();

    let r = blob(&s, "GET", path, &[], b"").await;
    assert_eq!(r.status, 200);
    let xml = String::from_utf8_lossy(&r.body);
    assert!(xml.contains("<StorageServiceProperties>"));
    assert!(xml.contains("<DeleteRetentionPolicy><Enabled>false</Enabled>"));

    let set: &[u8] = b"<?xml version=\"1.0\" encoding=\"utf-8\"?><StorageServiceProperties><DeleteRetentionPolicy><Enabled>true</Enabled><Days>7</Days></DeleteRetentionPolicy></StorageServiceProperties>";
    assert_eq!(blob(&s, "PUT", path, &[], set).await.status, 202);
    let r = blob(&s, "GET", path, &[], b"").await;
    let xml = String::from_utf8_lossy(&r.body);
    assert!(xml.contains("<DeleteRetentionPolicy><Enabled>true</Enabled><Days>7</Days>"));
    assert!(xml.contains("<HourMetrics>"));
    assert_eq!(blob(&s, "PUT", path, &[], b"nope").await.status, 400);
}
