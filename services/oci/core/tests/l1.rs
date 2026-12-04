// verifies(L1): CreateVcn, ListVcns, GetVcn, UpdateVcn, DeleteVcn, CreateSubnet, ListSubnets, GetSubnet, UpdateSubnet, DeleteSubnet, CreateInternetGateway, ListInternetGateways, GetInternetGateway, UpdateInternetGateway, DeleteInternetGateway, CreateNatGateway, ListNatGateways, GetNatGateway, UpdateNatGateway, DeleteNatGateway, CreateServiceGateway, ListServiceGateways, GetServiceGateway, UpdateServiceGateway, DeleteServiceGateway, CreateRouteTable, ListRouteTables, GetRouteTable, UpdateRouteTable, DeleteRouteTable, CreateSecurityList, ListSecurityLists, GetSecurityList, UpdateSecurityList, DeleteSecurityList, CreateNetworkSecurityGroup, ListNetworkSecurityGroups, GetNetworkSecurityGroup, UpdateNetworkSecurityGroup, DeleteNetworkSecurityGroup, CreateDhcpOptions, ListDhcpOptions, GetDhcpOptions, UpdateDhcpOptions, DeleteDhcpOptions, CreateDrg, ListDrgs, GetDrg, UpdateDrg, DeleteDrg, CreateDrgAttachment, ListDrgAttachments, GetDrgAttachment, UpdateDrgAttachment, DeleteDrgAttachment, CreateLocalPeeringGateway, ListLocalPeeringGateways, GetLocalPeeringGateway, UpdateLocalPeeringGateway, DeleteLocalPeeringGateway, CreatePublicIp, ListPublicIps, GetPublicIp, UpdatePublicIp, DeletePublicIp, ListServices, GetService, ListNetworkSecurityGroupSecurityRules, AddNetworkSecurityGroupSecurityRules, UpdateNetworkSecurityGroupSecurityRules, RemoveNetworkSecurityGroupSecurityRules, ConnectLocalPeeringGateways, GetPublicIpByIpAddress, GetDrgRedundancyStatus, CreateRemotePeeringConnection, ListRemotePeeringConnections, GetRemotePeeringConnection, UpdateRemotePeeringConnection, DeleteRemotePeeringConnection, RemoveExportDrgRouteDistribution
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const COMP: &str = "ocid1.compartment.oc1..c";
const V: &str = "/20160918";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_core::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{V}{path}"), &[], &body).await
}

async fn create(s: &TestServer, coll: &str, body: Value) -> Value {
    let r = call(s, "POST", &format!("/{coll}"), body).await;
    assert_eq!(r.status, 200, "{coll}: {:?}", r.json());
    assert!(r.header("etag").is_some());
    r.json()
}

/// Get, list, update and delete of one resource.
async fn round_trip(s: &TestServer, coll: &str, v: &Value, list_query: &str) {
    let id = v["id"].as_str().unwrap();
    let path = format!("/{coll}/{id}");
    assert_eq!(call(s, "GET", &path, Value::Null).await.json()["id"], id);
    let l = call(s, "GET", &format!("/{coll}?{list_query}"), Value::Null)
        .await
        .json();
    assert!(
        l.as_array().unwrap().iter().any(|x| x["id"] == id),
        "{coll} list"
    );
    let u = call(s, "PUT", &path, json!({"displayName": "renamed"}))
        .await
        .json();
    assert_eq!(u["displayName"], "renamed");
    assert_eq!(call(s, "DELETE", &path, Value::Null).await.status, 204);
    assert_eq!(call(s, "GET", &path, Value::Null).await.status, 404);
}

#[tokio::test]
async fn vcn_and_children() {
    let s = server().await;
    let vcn = create(
        &s,
        "vcns",
        json!({"compartmentId": COMP, "cidrBlocks": ["10.0.0.0/16"], "dnsLabel": "net"}),
    )
    .await;
    let vid = vcn["id"].as_str().unwrap();
    assert_eq!(vcn["cidrBlock"], "10.0.0.0/16");
    assert_eq!(vcn["vcnDomainName"], "net.oraclevcn.com");
    assert_eq!(vcn["lifecycleState"], "AVAILABLE");
    let rt_default = vcn["defaultRouteTableId"].as_str().unwrap();
    let sl = call(
        &s,
        "GET",
        &format!(
            "/securityLists/{}",
            vcn["defaultSecurityListId"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(sl["ingressSecurityRules"].as_array().unwrap().len(), 3);

    let in_vcn = format!("compartmentId={COMP}&vcnId={vid}");
    let sub = create(
        &s,
        "subnets",
        json!({"compartmentId": COMP, "vcnId": vid, "cidrBlock": "10.0.1.0/24", "dnsLabel": "a"}),
    )
    .await;
    assert_eq!(sub["routeTableId"], rt_default);
    assert_eq!(sub["virtualRouterIp"], "10.0.1.1");
    assert_eq!(sub["subnetDomainName"], "a.net.oraclevcn.com");

    let blocked = call(&s, "DELETE", &format!("/vcns/{vid}"), Value::Null).await;
    assert_eq!(blocked.status, 409);
    round_trip(&s, "subnets", &sub, &in_vcn).await;

    let svcs = call(&s, "GET", "/services", Value::Null).await.json();
    let all = svcs[0]["id"].as_str().unwrap();
    assert!(svcs[0]["cidrBlock"]
        .as_str()
        .unwrap()
        .starts_with("all-iad-services"));
    assert_eq!(
        call(&s, "GET", &format!("/services/{all}"), Value::Null)
            .await
            .json()["id"],
        all
    );
    let sgw = create(
        &s,
        "serviceGateways",
        json!({"compartmentId": COMP, "vcnId": vid, "services": [{"serviceId": all}]}),
    )
    .await;
    assert!(sgw["services"][0]["serviceName"].is_string());
    round_trip(&s, "serviceGateways", &sgw, &in_vcn).await;

    let ig = create(
        &s,
        "internetGateways",
        json!({"compartmentId": COMP, "vcnId": vid}),
    )
    .await;
    assert_eq!(ig["isEnabled"], true);
    round_trip(&s, "internetGateways", &ig, &in_vcn).await;

    let nat = create(
        &s,
        "natGateways",
        json!({"compartmentId": COMP, "vcnId": vid}),
    )
    .await;
    assert!(nat["natIp"].is_string());
    round_trip(&s, "natGateways", &nat, &in_vcn).await;

    for coll in ["routeTables", "securityLists", "dhcps"] {
        let v = create(&s, coll, json!({"compartmentId": COMP, "vcnId": vid})).await;
        round_trip(&s, coll, &v, &in_vcn).await;
    }

    let lpg_a = create(
        &s,
        "localPeeringGateways",
        json!({"compartmentId": COMP, "vcnId": vid}),
    )
    .await;
    let vcn2 = create(
        &s,
        "vcns",
        json!({"compartmentId": COMP, "cidrBlock": "10.1.0.0/16"}),
    )
    .await;
    let lpg_b = create(
        &s,
        "localPeeringGateways",
        json!({"compartmentId": COMP, "vcnId": vcn2["id"]}),
    )
    .await;
    let a = lpg_a["id"].as_str().unwrap();
    let r = call(
        &s,
        "POST",
        &format!("/localPeeringGateways/{a}/actions/connect"),
        json!({"peerId": lpg_b["id"]}),
    )
    .await;
    assert_eq!(r.status, 200);
    let got = call(
        &s,
        "GET",
        &format!("/localPeeringGateways/{a}"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(got["peeringStatus"], "PEERED");
    assert_eq!(got["peerAdvertisedCidr"], "10.1.0.0/16");
    round_trip(&s, "localPeeringGateways", &lpg_a, &in_vcn).await;
    let b = lpg_b["id"].as_str().unwrap();
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("/localPeeringGateways/{b}"),
            Value::Null
        )
        .await
        .json()["peeringStatus"],
        "REVOKED"
    );
    call(
        &s,
        "DELETE",
        &format!("/localPeeringGateways/{b}"),
        Value::Null,
    )
    .await;
    call(
        &s,
        "DELETE",
        &format!("/vcns/{}", vcn2["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;

    let nsg = create(
        &s,
        "networkSecurityGroups",
        json!({"compartmentId": COMP, "vcnId": vid}),
    )
    .await;
    let nid = nsg["id"].as_str().unwrap();
    let added = call(
        &s,
        "POST",
        &format!("/networkSecurityGroups/{nid}/actions/addSecurityRules"),
        json!({"securityRules": [{"direction": "INGRESS", "protocol": "6", "source": "0.0.0.0/0"}]}),
    )
    .await
    .json();
    let rid = added["securityRules"][0]["id"].clone();
    let updated = call(
        &s,
        "POST",
        &format!("/networkSecurityGroups/{nid}/actions/updateSecurityRules"),
        json!({"securityRules": [{"id": rid, "direction": "INGRESS", "protocol": "17", "source": "10.0.0.0/8"}]}),
    )
    .await
    .json();
    assert_eq!(updated["securityRules"][0]["protocol"], "17");
    let rules = call(
        &s,
        "GET",
        &format!("/networkSecurityGroups/{nid}/securityRules?direction=INGRESS"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(rules.as_array().unwrap().len(), 1);
    let read = call(
        &s,
        "GET",
        &format!("/networkSecurityGroups/{nid}"),
        Value::Null,
    )
    .await
    .json();
    assert!(read.get("x-mcle-securityRules").is_none());
    call(
        &s,
        "POST",
        &format!("/networkSecurityGroups/{nid}/actions/removeSecurityRules"),
        json!({"securityRuleIds": [rid]}),
    )
    .await;
    let rules = call(
        &s,
        "GET",
        &format!("/networkSecurityGroups/{nid}/securityRules"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(rules, json!([]));
    round_trip(&s, "networkSecurityGroups", &nsg, &in_vcn).await;

    let drg = create(&s, "drgs", json!({"compartmentId": COMP})).await;
    assert!(drg["defaultDrgRouteTables"]["vcn"].is_string());
    let red = call(
        &s,
        "GET",
        &format!("/drgs/{}/redundancyStatus", drg["id"].as_str().unwrap()),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(red["status"], "NOT_AVAILABLE");
    let att = create(
        &s,
        "drgAttachments",
        json!({"drgId": drg["id"], "vcnId": vid}),
    )
    .await;
    assert_eq!(att["lifecycleState"], "ATTACHED");
    assert_eq!(att["networkDetails"]["id"], vid);
    let aid = att["id"].as_str().unwrap();
    let r = call(
        &s,
        "POST",
        &format!("/drgAttachments/{aid}/actions/removeExportDrgRouteDistribution"),
        Value::Null,
    )
    .await
    .json();
    assert!(r["exportDrgRouteDistributionId"].is_null());
    let rpc = create(
        &s,
        "remotePeeringConnections",
        json!({"compartmentId": COMP, "drgId": drg["id"]}),
    )
    .await;
    assert_eq!(rpc["peeringStatus"], "NEW");
    round_trip(
        &s,
        "remotePeeringConnections",
        &rpc,
        &format!("compartmentId={COMP}"),
    )
    .await;
    let busy = call(
        &s,
        "DELETE",
        &format!("/drgs/{}", drg["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(busy.status, 409);
    round_trip(&s, "drgAttachments", &att, &format!("compartmentId={COMP}")).await;
    round_trip(&s, "drgs", &drg, &format!("compartmentId={COMP}")).await;

    let ip = create(
        &s,
        "publicIps",
        json!({"compartmentId": COMP, "lifetime": "RESERVED"}),
    )
    .await;
    let found = call(
        &s,
        "POST",
        "/publicIps/actions/getByIpAddress",
        json!({"ipAddress": ip["ipAddress"]}),
    )
    .await
    .json();
    assert_eq!(found["id"], ip["id"]);
    round_trip(&s, "publicIps", &ip, &format!("compartmentId={COMP}")).await;

    round_trip(&s, "vcns", &vcn, &format!("compartmentId={COMP}")).await;
    let dangling = call(
        &s,
        "GET",
        &format!("/routeTables/{rt_default}"),
        Value::Null,
    )
    .await;
    assert_eq!(dangling.status, 404);
}
