#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): managedZones.create, managedZones.get, managedZones.list, managedZones.patch, managedZones.update, managedZones.delete, resourceRecordSets.create, resourceRecordSets.get, resourceRecordSets.list, resourceRecordSets.patch, resourceRecordSets.delete, changes.create, changes.get, changes.list

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_dns::facade(host, &*a)], vec![a])
    })
    .await
}

const ZONES: &str = "/dns/v1/projects/p/managedZones";

#[tokio::test]
async fn zones_record_sets_and_changes() {
    let s = server().await;
    let r = s
        .json(
            "POST",
            ZONES,
            &[],
            &json!({"name": "z1", "dnsName": "example.com.", "description": "d"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.json());
    assert_eq!(r.json()["nameServers"].as_array().unwrap().len(), 4);
    assert_eq!(
        s.json("POST", ZONES, &[], &json!({"name": "z2", "dnsName": "bad"}))
            .await
            .status,
        400
    );
    let z = format!("{ZONES}/z1");
    let r = s.json("PATCH", &z, &[], &json!({"description": "e"})).await;
    assert_eq!(r.json()["status"], "done");
    s.json(
        "PUT",
        &z,
        &[],
        &json!({"name": "z1", "dnsName": "example.com.", "labels": {"a": "b"}}),
    )
    .await;
    let zone = s.json("GET", &z, &[], &Value::Null).await.json();
    assert_eq!(zone["description"], "e");
    assert_eq!(zone["labels"]["a"], "b");
    assert_eq!(
        s.json("GET", ZONES, &[], &Value::Null).await.json()["managedZones"][0]["name"],
        "z1"
    );

    let sets = s
        .json("GET", &format!("{z}/rrsets"), &[], &Value::Null)
        .await
        .json();
    assert_eq!(sets["rrsets"].as_array().unwrap().len(), 2);
    let www = json!({"name": "www.example.com.", "type": "A", "ttl": 300, "rrdatas": ["1.2.3.4"]});
    let r = s
        .json(
            "POST",
            &format!("{z}/changes"),
            &[],
            &json!({"additions": [www]}),
        )
        .await;
    assert_eq!(r.json()["status"], "done");
    let id = r.json()["id"].as_str().unwrap().to_string();
    assert_eq!(
        s.json("GET", &format!("{z}/changes/{id}"), &[], &Value::Null)
            .await
            .json()["status"],
        "done"
    );
    assert_eq!(
        s.json(
            "POST",
            &format!("{z}/changes"),
            &[],
            &json!({"additions": [www]})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        s.json("GET", &format!("{z}/changes"), &[], &Value::Null)
            .await
            .json()["changes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let r = s
        .json(
            "GET",
            &format!("{z}/rrsets?name=www.example.com.&type=A"),
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(r.json()["rrsets"][0]["rrdatas"][0], "1.2.3.4");

    let api = json!({"name": "api.example.com.", "type": "CNAME", "ttl": 60, "rrdatas": ["www.example.com."]});
    assert_eq!(
        s.json("POST", &format!("{z}/rrsets"), &[], &api)
            .await
            .json()["type"],
        "CNAME"
    );
    let one = format!("{z}/rrsets/api.example.com./CNAME");
    assert_eq!(
        s.json("PATCH", &one, &[], &json!({"ttl": 120}))
            .await
            .json()["ttl"],
        120
    );
    assert_eq!(
        s.json("GET", &one, &[], &Value::Null).await.json()["ttl"],
        120
    );
    assert_eq!(s.json("DELETE", &z, &[], &Value::Null).await.status, 409);
    s.json("DELETE", &one, &[], &Value::Null).await;
    assert_eq!(s.json("GET", &one, &[], &Value::Null).await.status, 404);
    s.json(
        "POST",
        &format!("{z}/changes"),
        &[],
        &json!({"deletions": [www]}),
    )
    .await;
    assert_eq!(s.json("DELETE", &z, &[], &Value::Null).await.status, 204);
    assert_eq!(s.json("GET", &z, &[], &Value::Null).await.status, 404);
}
