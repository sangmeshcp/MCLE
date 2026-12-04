// verifies(L1): CreateZone, ListZones, GetZone, UpdateZone, DeleteZone, GetZoneRecords, PatchZoneRecords, UpdateZoneRecords, GetRRSet, UpdateRRSet, PatchRRSet, DeleteRRSet
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20180115{path}"),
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

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_dns::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn zones_and_records() {
    let s = server().await;
    let z = ok(
        &s,
        "POST",
        "/zones",
        json!({"compartmentId": T, "name": "ex.com", "zoneType": "PRIMARY"}),
    )
    .await;
    let zid = id(&z);
    assert!(zid.starts_with("ocid1.dns-zone.oc1.."));
    assert_eq!(z["nameservers"].as_array().unwrap().len(), 4);
    assert_eq!(
        call(
            &s,
            "POST",
            "/zones",
            json!({"compartmentId": T, "name": "ex.com"})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(&s, "GET", "/zones/ex.com", Value::Null).await["id"],
        zid.as_str()
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/zones?compartmentId={T}&name=ex.com"),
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
            &format!("/zones/{zid}"),
            json!({"freeformTags": {"a": "b"}})
        )
        .await["freeformTags"]["a"],
        "b"
    );
    let recs = ok(&s, "GET", &format!("/zones/{zid}/records"), Value::Null).await;
    assert_eq!(recs["items"].as_array().unwrap().len(), 5);

    let set = ok(
        &s,
        "PUT",
        "/zones/ex.com/records/www.ex.com/A",
        json!({"items": [
        {"domain": "www.ex.com", "rtype": "A", "rdata": "192.0.2.1", "ttl": 60},
        {"domain": "www.ex.com", "rtype": "A", "rdata": "192.0.2.2", "ttl": 60}]}),
    )
    .await;
    assert_eq!(set["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/zones/{zid}/records/www.ex.com/A"),
            Value::Null
        )
        .await["items"][0]["ttl"],
        60
    );
    assert_eq!(
        call(
            &s,
            "PATCH",
            &format!("/zones/{zid}/records/www.ex.com/A"),
            json!({"items": [{"operation": "PROHIBIT"}]})
        )
        .await
        .status,
        412
    );
    let p = ok(&s, "PATCH", &format!("/zones/{zid}/records/www.ex.com/A"), json!({"items": [
        {"operation": "REMOVE", "rdata": "192.0.2.1"}, {"operation": "ADD", "rdata": "192.0.2.3", "ttl": 60}]})).await;
    let rdata: Vec<&Value> = p["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["rdata"])
        .collect();
    assert_eq!(rdata, [&json!("192.0.2.2"), &json!("192.0.2.3")]);
    let c = ok(&s, "PATCH", &format!("/zones/{zid}/records"), json!({"items": [
        {"operation": "ADD", "domain": "app.ex.com", "rtype": "CNAME", "rdata": "www.ex.com", "ttl": 300}]})).await;
    assert!(c["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["rdata"] == "www.ex.com."));
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/zones/{zid}/records/www.ex.com/A"),
            Value::Null
        )
        .await
        .status,
        204
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/zones/{zid}/records/www.ex.com/A"),
            Value::Null
        )
        .await["items"],
        json!([])
    );
    let all = ok(
        &s,
        "PUT",
        &format!("/zones/{zid}/records"),
        json!({"items": [
        {"domain": "ex.com", "rtype": "TXT", "rdata": "\"v=spf1 -all\"", "ttl": 300}]}),
    )
    .await;
    assert_eq!(all["items"].as_array().unwrap().len(), 6);
    assert!(
        ok(&s, "GET", &format!("/zones/{zid}"), Value::Null).await["serial"]
            .as_i64()
            .unwrap()
            > 1
    );
    assert_eq!(
        call(&s, "DELETE", "/zones/ex.com", Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "GET", &format!("/zones/{zid}"), Value::Null)
            .await
            .status,
        404
    );
}
