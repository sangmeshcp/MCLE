#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/privatedns: PrivateZones_CreateOrUpdate, PrivateZones_Get, PrivateZones_Update, PrivateZones_List, PrivateZones_ListByResourceGroup, PrivateZones_Delete, RecordSets_CreateOrUpdate, RecordSets_Get, RecordSets_Update, RecordSets_ListByType, RecordSets_List, RecordSets_Delete, VirtualNetworkLinks_CreateOrUpdate, VirtualNetworkLinks_Get, VirtualNetworkLinks_Update, VirtualNetworkLinks_List, VirtualNetworkLinks_Delete

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2024-06-01";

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
            vec![mcle_svc_azure_privatedns::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let zone =
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.Network/privateDnsZones/ex.com");

    let r = s
        .json(
            "PUT",
            &format!("{zone}{V}"),
            &[],
            &json!({"location": "global"}),
        )
        .await;
    assert_eq!(r.status, 201);
    assert_eq!(r.json()["properties"]["numberOfVirtualNetworkLinks"], 0);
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
        format!("{SUB}/providers/Microsoft.Network/privateDnsZones{V}"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.Network/privateDnsZones{V}"),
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
        soa.json()["properties"]["soaRecord"]["host"],
        "azureprivatedns.net"
    );

    let a = format!("{zone}/A/www");
    let r = s
        .json(
            "PUT",
            &format!("{a}{V}"),
            &[],
            &json!({"properties": {"ttl": 300, "aRecords": [{"ipv4Address": "10.0.0.1"}]}}),
        )
        .await;
    assert_eq!(r.status, 201);
    assert_eq!(r.json()["properties"]["fqdn"], "www.ex.com.");
    assert_eq!(r.json()["type"], "Microsoft.Network/privateDnsZones/A");
    let r = s
        .json(
            "PATCH",
            &format!("{a}{V}"),
            &[],
            &json!({"properties": {"ttl": 60}}),
        )
        .await;
    assert_eq!(r.json()["properties"]["ttl"], 60);
    assert_eq!(
        r.json()["properties"]["aRecords"][0]["ipv4Address"],
        "10.0.0.1"
    );
    for list in ["ALL", "A"] {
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

    let link = format!("{zone}/virtualNetworkLinks/l1");
    let vnet = format!("{SUB}/resourceGroups/rg/providers/Microsoft.Network/virtualNetworks/v");
    let r = s
        .json(
            "PUT",
            &format!("{link}{V}"),
            &[],
            &json!({"location": "global", "properties": {"virtualNetwork": {"id": vnet}}}),
        )
        .await;
    assert_eq!(r.status, 201);
    assert_eq!(
        r.json()["properties"]["virtualNetworkLinkState"],
        "Completed"
    );
    let r = s
        .json(
            "PATCH",
            &format!("{link}{V}"),
            &[],
            &json!({"properties": {"registrationEnabled": true}}),
        )
        .await;
    assert_eq!(r.json()["properties"]["registrationEnabled"], true);
    assert_eq!(
        s.json("GET", &format!("{link}{V}"), &[], &Value::Null)
            .await
            .status,
        200
    );
    let r = s
        .json(
            "GET",
            &format!("{zone}/virtualNetworkLinks{V}"),
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(names(&r.json()), ["l1"]);
    assert_eq!(
        s.json("DELETE", &format!("{link}{V}"), &[], &Value::Null)
            .await
            .status,
        200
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
