#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/dns: Zones_CreateOrUpdate, Zones_Get, Zones_Update, Zones_List, Zones_ListByResourceGroup, Zones_Delete, RecordSets_CreateOrUpdate, RecordSets_Get, RecordSets_Update, RecordSets_ListByType, RecordSets_ListByDnsZone, RecordSets_ListAllByDnsZone, RecordSets_Delete

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2018-05-01";

fn names(v: &Value) -> Vec<String> {
    let mut n: Vec<String> = v["value"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap().to_string())
        .collect();
    n.sort();
    n
}

#[tokio::test]
async fn zones_and_record_sets() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_dns::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let zone = format!("{SUB}/resourceGroups/rg/providers/Microsoft.Network/dnsZones/ex.com");

    let r = s
        .json(
            "PUT",
            &format!("{zone}{V}"),
            &[],
            &json!({"location": "global"}),
        )
        .await;
    assert_eq!(r.status, 201);
    assert_eq!(
        r.json()["properties"]["nameServers"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let r = s
        .json(
            "PATCH",
            &format!("{zone}{V}"),
            &[],
            &json!({"tags": {"k": "v"}}),
        )
        .await;
    assert_eq!(r.json()["tags"], json!({"k": "v"}));
    assert_eq!(
        s.json("GET", &format!("{zone}{V}"), &[], &Value::Null)
            .await
            .json()["tags"]["k"],
        "v"
    );
    for list in [
        format!("{SUB}/providers/Microsoft.Network/dnszones{V}"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.Network/dnsZones{V}"),
    ] {
        assert_eq!(
            names(&s.json("GET", &list, &[], &Value::Null).await.json()),
            ["ex.com"]
        );
    }

    let soa = s
        .json("GET", &format!("{zone}/SOA/@{V}"), &[], &Value::Null)
        .await;
    assert_eq!(soa.status, 200);
    assert_eq!(
        soa.json()["properties"]["SOARecord"]["email"],
        "azuredns-hostmaster.microsoft.com"
    );

    let a = format!("{zone}/A/www");
    let r = s
        .json(
            "PUT",
            &format!("{a}{V}"),
            &[],
            &json!({"properties": {"TTL": 300, "ARecords": [{"ipv4Address": "10.0.0.1"}]}}),
        )
        .await;
    assert_eq!(r.status, 201);
    assert_eq!(r.json()["properties"]["fqdn"], "www.ex.com.");
    assert_eq!(r.json()["type"], "Microsoft.Network/dnsZones/A");
    let r = s
        .json(
            "PATCH",
            &format!("{a}{V}"),
            &[],
            &json!({"properties": {"TTL": 60}}),
        )
        .await;
    assert_eq!(r.json()["properties"]["TTL"], 60);
    assert_eq!(
        r.json()["properties"]["ARecords"][0]["ipv4Address"],
        "10.0.0.1"
    );
    for list in ["recordsets", "all", "A"] {
        let r = s
            .json("GET", &format!("{zone}/{list}{V}"), &[], &Value::Null)
            .await;
        assert!(names(&r.json()).contains(&"www".to_string()), "{list}");
    }
    assert_eq!(
        s.json("DELETE", &format!("{a}{V}"), &[], &Value::Null)
            .await
            .status,
        200
    );
    assert_eq!(
        s.json("GET", &format!("{a}{V}"), &[], &Value::Null)
            .await
            .status,
        404
    );

    assert_eq!(
        s.json("DELETE", &format!("{zone}{V}"), &[], &Value::Null)
            .await
            .status,
        200
    );
    assert_eq!(
        s.json("GET", &format!("{zone}/SOA/@{V}"), &[], &Value::Null)
            .await
            .status,
        404
    );
}
