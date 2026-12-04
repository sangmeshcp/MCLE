// verifies(L1): list_dnszones, create_dnszone, get_dnszone, update_dnszone, delete_dnszone
// verifies(L1): list_resource_records, create_resource_record, get_resource_record, update_resource_record, delete_resource_record
// verifies(L1): list_permitted_networks, create_permitted_network, get_permitted_network, delete_permitted_network
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_cloud_ibm::records::{NS, RESOURCE_INSTANCE};
use mcle_sdk::{SandboxId, Store};
use mcle_testkit::TestServer;
use serde_json::{json, Value};

const GUID: &str = "d0d0d0d0-0000-4000-8000-0000000000d5";
const H: &[(&str, &str)] = &[("host", "api.dns-svcs.cloud.ibm.com")];
const VPC: &str = "crn:v1:bluemix:public:is:us-south:a/acc::vpc:r006-1";

#[tokio::test]
async fn zones_records_networks() {
    let s = TestServer::start(|host| {
        let i = json!({"guid": GUID, "resource_id": "dns-svcs", "state": "active", "region_id": "global"});
        Store::new(host.state.clone(), NS)
            .put(&SandboxId::default(), &format!("{}/{GUID}", RESOURCE_INSTANCE.key), &i)
            .unwrap();
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_dnssvcs::facade(host, &*a)], vec![a])
    })
    .await;
    let base = format!("/v1/instances/{GUID}/dnszones");
    assert_eq!(
        s.json("GET", "/v1/instances/nope/dnszones", H, &Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        s.json("POST", &base, H, &json!({"name": "ibm.com"}))
            .await
            .status,
        400
    );
    let z = s
        .json(
            "POST",
            &base,
            H,
            &json!({"name": "example.com", "label": "l"}),
        )
        .await
        .json();
    let zid = z["id"].as_str().unwrap().to_string();
    assert!(zid.starts_with("example.com:"));
    assert_eq!(z["state"], "PENDING_NETWORK_ADD");
    assert_eq!(
        s.json("POST", &base, H, &json!({"name": "example.com"}))
            .await
            .status,
        409
    );
    let zone = format!("{base}/{zid}");
    assert_eq!(
        s.json("PATCH", &zone, H, &json!({"description": "d"}))
            .await
            .json()["description"],
        "d"
    );
    assert_eq!(
        s.json("GET", &base, H, &Value::Null).await.json()["total_count"],
        1
    );

    let recs = format!("{zone}/resource_records");
    assert_eq!(
        s.json(
            "POST",
            &recs,
            H,
            &json!({"type": "A", "name": "www", "rdata": {"ip": "nope"}})
        )
        .await
        .status,
        400
    );
    let a = s
        .json(
            "POST",
            &recs,
            H,
            &json!({"type": "A", "name": "www", "rdata": {"ip": "10.0.0.1"}}),
        )
        .await
        .json();
    assert_eq!(a["name"], "www.example.com");
    assert_eq!(a["ttl"], 900);
    assert_eq!(
        s.json(
            "POST",
            &recs,
            H,
            &json!({"type": "CNAME", "name": "www", "rdata": {"cname": "x.example.com"}})
        )
        .await
        .status,
        409
    );
    let srv = s
        .json(
            "POST",
            &recs,
            H,
            &json!({"type": "SRV", "name": "sip", "service": "_sip", "protocol": "_udp",
        "rdata": {"priority": 1, "weight": 1, "port": 5060, "target": "sip.example.com"}}),
        )
        .await
        .json();
    assert_eq!(srv["name"], "_sip._udp.sip.example.com");
    let one = format!("{recs}/{}", a["id"].as_str().unwrap());
    let up = s
        .json(
            "PUT",
            &one,
            H,
            &json!({"rdata": {"ip": "10.0.0.2"}, "ttl": 300}),
        )
        .await
        .json();
    assert_eq!(up["rdata"]["ip"], "10.0.0.2");
    assert_eq!(up["name"], "www.example.com");
    assert_eq!(
        s.json("GET", &one, H, &Value::Null).await.json()["ttl"],
        300
    );
    assert_eq!(
        s.json("GET", &recs, H, &Value::Null).await.json()["resource_records"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(s.json("DELETE", &one, H, &Value::Null).await.status, 204);

    let nets = format!("{zone}/permitted_networks");
    let n = s
        .json(
            "POST",
            &nets,
            H,
            &json!({"type": "vpc", "permitted_network": {"vpc_crn": VPC}}),
        )
        .await
        .json();
    assert_eq!(n["state"], "ACTIVE");
    assert_eq!(
        s.json("GET", &zone, H, &Value::Null).await.json()["state"],
        "ACTIVE"
    );
    assert_eq!(
        s.json(
            "POST",
            &nets,
            H,
            &json!({"type": "vpc", "permitted_network": {"vpc_crn": VPC}})
        )
        .await
        .status,
        409
    );
    let net = format!("{nets}/{}", n["id"].as_str().unwrap());
    assert_eq!(
        s.json("GET", &net, H, &Value::Null).await.json()["permitted_network"]["vpc_crn"],
        VPC
    );
    assert_eq!(
        s.json("GET", &nets, H, &Value::Null).await.json()["permitted_networks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(s.json("DELETE", &zone, H, &Value::Null).await.status, 409);
    assert_eq!(s.json("DELETE", &net, H, &Value::Null).await.status, 202);
    assert_eq!(s.json("DELETE", &zone, H, &Value::Null).await.status, 204);
    assert_eq!(s.json("GET", &zone, H, &Value::Null).await.status, 404);
}
