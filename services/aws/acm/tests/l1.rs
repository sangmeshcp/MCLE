#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/acm: RequestCertificate, ImportCertificate, DescribeCertificate, GetCertificate, ListCertificates, DeleteCertificate, ListTagsForCertificate, AddTagsToCertificate, RemoveTagsFromCertificate, UpdateCertificateOptions

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_acm::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, op: &str, body: Value) -> TestResponse {
    let target = format!("CertificateManager.{op}");
    let h = [
        ("x-amz-target", target.as_str()),
        ("content-type", "application/x-amz-json-1.1"),
    ];
    s.request("POST", "/", &h, body.to_string()).await
}

#[tokio::test]
async fn certificate_lifecycle() {
    let s = server().await;
    let r = call(
        &s,
        "RequestCertificate",
        json!({"DomainName": "example.com", "SubjectAlternativeNames": ["*.example.com"], "ValidationMethod": "DNS"}),
    )
    .await;
    assert_eq!(r.status, 200);
    let arn = r.json()["CertificateArn"].as_str().unwrap().to_string();
    assert!(arn.starts_with("arn:aws:acm:us-east-1:000000000000:certificate/"));

    let c = call(&s, "DescribeCertificate", json!({"CertificateArn": arn}))
        .await
        .json();
    let c = &c["Certificate"];
    assert_eq!(c["Status"], "ISSUED");
    assert_eq!(
        c["SubjectAlternativeNames"],
        json!(["example.com", "*.example.com"])
    );
    let dvo = c["DomainValidationOptions"].as_array().unwrap();
    assert_eq!(dvo.len(), 2);
    assert_eq!(dvo[1]["ValidationDomain"], "example.com");
    assert_eq!(dvo[0]["ResourceRecord"], dvo[1]["ResourceRecord"]);
    assert!(dvo[0]["ResourceRecord"]["Name"]
        .as_str()
        .unwrap()
        .ends_with(".example.com."));

    let tags = json!([{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}]);
    let r = call(
        &s,
        "AddTagsToCertificate",
        json!({"CertificateArn": arn, "Tags": tags}),
    )
    .await;
    assert_eq!(r.status, 200);
    let r = call(
        &s,
        "RemoveTagsFromCertificate",
        json!({"CertificateArn": arn, "Tags": [{"Key": "a"}]}),
    )
    .await;
    assert_eq!(r.status, 200);
    let t = call(&s, "ListTagsForCertificate", json!({"CertificateArn": arn}))
        .await
        .json();
    assert_eq!(t["Tags"], json!([{"Key": "b", "Value": "2"}]));

    let r = call(
        &s,
        "UpdateCertificateOptions",
        json!({"CertificateArn": arn, "Options": {"CertificateTransparencyLoggingPreference": "DISABLED"}}),
    )
    .await;
    assert_eq!(r.status, 200);
    let c = call(&s, "DescribeCertificate", json!({"CertificateArn": arn}))
        .await
        .json();
    assert_eq!(
        c["Certificate"]["Options"]["CertificateTransparencyLoggingPreference"],
        "DISABLED"
    );
    assert_eq!(c["Certificate"]["Options"]["Export"], "DISABLED");

    let imported = call(
        &s,
        "ImportCertificate",
        json!({"Certificate": "Q0VSVA==", "PrivateKey": "S0VZ"}),
    )
    .await
    .json();
    let iarn = imported["CertificateArn"].as_str().unwrap().to_string();
    let g = call(&s, "GetCertificate", json!({"CertificateArn": iarn}))
        .await
        .json();
    assert_eq!(g["Certificate"], "Q0VSVA==");
    assert!(g.get("PrivateKey").is_none());
    let d = call(&s, "DescribeCertificate", json!({"CertificateArn": iarn}))
        .await
        .json();
    assert_eq!(d["Certificate"]["Type"], "IMPORTED");

    let l = call(&s, "ListCertificates", json!({})).await.json();
    assert_eq!(l["CertificateSummaryList"].as_array().unwrap().len(), 2);

    assert_eq!(
        call(&s, "DeleteCertificate", json!({"CertificateArn": arn}))
            .await
            .status,
        200
    );
    let r = call(&s, "DescribeCertificate", json!({"CertificateArn": arn})).await;
    assert_eq!(r.json()["__type"], "ResourceNotFoundException");
}
