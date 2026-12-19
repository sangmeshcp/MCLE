#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): buckets.insert, buckets.get, buckets.patch, buckets.update, buckets.delete, buckets.list, buckets.getIamPolicy, buckets.setIamPolicy, buckets.testIamPermissions, objects.insert, objects.insert.media, objects.get, objects.patch, objects.delete, objects.list

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_storage::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn buckets_iam_and_objects() {
    let s = server().await;
    let r = s
        .json(
            "POST",
            "/storage/v1/b?project=p",
            &[],
            &json!({"name": "bkt", "location": "us-central1", "labels": {"a": "b"}}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.json());
    assert_eq!(r.json()["location"], "US-CENTRAL1");
    assert_eq!(r.json()["locationType"], "region");
    assert_eq!(
        s.json(
            "POST",
            "/storage/v1/b?project=p",
            &[],
            &json!({"name": "bkt"})
        )
        .await
        .status,
        409
    );
    let r = s
        .json(
            "PATCH",
            "/storage/v1/b/bkt",
            &[],
            &json!({"labels": {"c": "d"}, "versioning": {"enabled": true}}),
        )
        .await;
    assert_eq!(r.json()["labels"], json!({"a": "b", "c": "d"}));
    assert_eq!(r.json()["metageneration"], "2");
    let r = s
        .json(
            "PUT",
            "/storage/v1/b/bkt",
            &[],
            &json!({"name": "bkt", "labels": {"x": "y"}}),
        )
        .await;
    assert_eq!(r.json()["labels"], json!({"x": "y"}));
    assert!(r.json().get("versioning").is_none());
    assert_eq!(
        s.json("GET", "/storage/v1/b?project=p", &[], &Value::Null)
            .await
            .json()["items"][0]["name"],
        "bkt"
    );

    let policy = json!({"bindings": [{"role": "roles/viewer", "members": ["allUsers"]}]});
    let r = s.json("PUT", "/storage/v1/b/bkt/iam", &[], &policy).await;
    assert_eq!(r.json()["resourceId"], "projects/_/buckets/bkt");
    let r = s
        .json("GET", "/storage/v1/b/bkt/iam", &[], &Value::Null)
        .await;
    assert_eq!(r.json()["bindings"][0]["members"][0], "allUsers");
    let r = s
        .json(
            "GET",
            "/storage/v1/b/bkt/iam/testPermissions?permissions=storage.buckets.get&permissions=storage.buckets.delete",
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(r.json()["permissions"], json!(["storage.buckets.get"]));

    let body = "--XX\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{\"name\":\"hello.txt\",\"metadata\":{\"k\":\"v\"}}\r\n--XX\r\nContent-Type: text/plain\r\n\r\nhello\r\n--XX--";
    let r = s
        .request(
            "POST",
            "/upload/storage/v1/b/bkt/o?uploadType=multipart",
            &[("content-type", "multipart/related; boundary=XX")],
            body,
        )
        .await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let o = r.json();
    assert_eq!(o["size"], "5");
    assert_eq!(o["md5Hash"], "XUFAKrxLKna5cZ2REBfFkg==");
    assert_eq!(o["crc32c"], "mnG7TA==");
    assert_eq!(o["contentType"], "text/plain");
    assert!(o.get("data").is_none());
    let r = s
        .request(
            "POST",
            "/upload/storage/v1/b/bkt/o?uploadType=media&name=raw.bin",
            &[("content-type", "application/octet-stream")],
            "abc",
        )
        .await;
    assert_eq!(r.json()["size"], "3");
    let r = s
        .request("GET", "/storage/v1/b/bkt/o/hello.txt?alt=media", &[], "")
        .await;
    assert_eq!(&r.body[..], b"hello");
    let r = s
        .json("GET", "/storage/v1/b/bkt/o/hello.txt", &[], &Value::Null)
        .await;
    assert_eq!(r.json()["metadata"]["k"], "v");
    let r = s
        .json(
            "PATCH",
            "/storage/v1/b/bkt/o/hello.txt",
            &[],
            &json!({"cacheControl": "no-cache"}),
        )
        .await;
    assert_eq!(r.json()["cacheControl"], "no-cache");
    let r = s
        .json(
            "POST",
            "/storage/v1/b/bkt/o",
            &[],
            &json!({"name": "meta-only"}),
        )
        .await;
    assert_eq!(r.json()["size"], "0");
    let l = s
        .json("GET", "/storage/v1/b/bkt/o?prefix=h", &[], &Value::Null)
        .await
        .json();
    assert_eq!(l["items"].as_array().unwrap().len(), 1);

    assert_eq!(
        s.json("DELETE", "/storage/v1/b/bkt", &[], &Value::Null)
            .await
            .status,
        409
    );
    for o in ["hello.txt", "raw.bin", "meta-only"] {
        assert_eq!(
            s.json(
                "DELETE",
                &format!("/storage/v1/b/bkt/o/{o}"),
                &[],
                &Value::Null
            )
            .await
            .status,
            204
        );
    }
    assert_eq!(
        s.json("GET", "/storage/v1/b/bkt/o/hello.txt", &[], &Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        s.json("DELETE", "/storage/v1/b/bkt", &[], &Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        s.json("GET", "/storage/v1/b/bkt", &[], &Value::Null)
            .await
            .status,
        404
    );
}
