#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.keyRings.create, projects.locations.keyRings.get, projects.locations.keyRings.list, projects.locations.keyRings.getIamPolicy, projects.locations.keyRings.setIamPolicy, projects.locations.keyRings.testIamPermissions, projects.locations.keyRings.cryptoKeys.create, projects.locations.keyRings.cryptoKeys.get, projects.locations.keyRings.cryptoKeys.list, projects.locations.keyRings.cryptoKeys.patch, projects.locations.keyRings.cryptoKeys.getIamPolicy, projects.locations.keyRings.cryptoKeys.setIamPolicy, projects.locations.keyRings.cryptoKeys.testIamPermissions, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.get, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.list, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.destroy, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.restore, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.create

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_cloudkms::facade(host, &*a)], vec![a])
    })
    .await
}

const RINGS: &str = "/v1/projects/p/locations/global/keyRings";

#[tokio::test]
async fn key_rings_keys_and_versions() {
    let s = server().await;
    let r = s
        .json("POST", &format!("{RINGS}?keyRingId=r1"), &[], &json!({}))
        .await;
    assert_eq!(r.status, 200, "{}", r.json());
    assert_eq!(r.json()["name"], "projects/p/locations/global/keyRings/r1");
    assert!(r.json()["createTime"].is_string());
    assert_eq!(
        s.json("GET", RINGS, &[], &Value::Null).await.json()["totalSize"],
        1
    );
    let ring = format!("{RINGS}/r1");
    assert_eq!(s.json("GET", &ring, &[], &Value::Null).await.status, 200);

    let keys = format!("{ring}/cryptoKeys");
    let r = s
        .json(
            "POST",
            &format!("{keys}?cryptoKeyId=k1"),
            &[],
            &json!({"purpose": "ENCRYPT_DECRYPT", "rotationPeriod": "7776000s"}),
        )
        .await;
    let key = r.json();
    assert_eq!(key["primary"]["state"], "ENABLED");
    assert_eq!(
        key["versionTemplate"]["algorithm"],
        "GOOGLE_SYMMETRIC_ENCRYPTION"
    );
    assert!(key["primary"]["name"]
        .as_str()
        .unwrap()
        .ends_with("/cryptoKeys/k1/cryptoKeyVersions/1"));
    let r = s
        .json(
            "PATCH",
            &format!("{keys}/k1?updateMask=labels"),
            &[],
            &json!({"labels": {"a": "b"}}),
        )
        .await;
    assert_eq!(r.json()["labels"]["a"], "b");
    assert_eq!(
        s.json("GET", &keys, &[], &Value::Null).await.json()["cryptoKeys"][0]["purpose"],
        "ENCRYPT_DECRYPT"
    );

    let versions = format!("{keys}/k1/cryptoKeyVersions");
    let r = s.json("POST", &versions, &[], &json!({})).await;
    assert!(r.json()["name"]
        .as_str()
        .unwrap()
        .ends_with("/cryptoKeyVersions/2"));
    let l = s.json("GET", &versions, &[], &Value::Null).await.json();
    assert_eq!(l["totalSize"], 2);
    let r = s
        .json("POST", &format!("{versions}/1:destroy"), &[], &json!({}))
        .await;
    assert_eq!(r.json()["state"], "DESTROY_SCHEDULED");
    assert!(r.json()["destroyTime"].is_string());
    let r = s
        .json("POST", &format!("{versions}/1:restore"), &[], &json!({}))
        .await;
    assert_eq!(r.json()["state"], "DISABLED");
    assert_eq!(
        s.json("GET", &format!("{versions}/2"), &[], &Value::Null)
            .await
            .json()["state"],
        "ENABLED"
    );

    for base in [ring.clone(), format!("{keys}/k1")] {
        let policy = json!({"policy": {"bindings": [{"role": "roles/cloudkms.cryptoKeyEncrypter", "members": ["user:a@example.com"]}]}});
        assert_eq!(
            s.json("POST", &format!("{base}:setIamPolicy"), &[], &policy)
                .await
                .status,
            200
        );
        let r = s
            .json("GET", &format!("{base}:getIamPolicy"), &[], &Value::Null)
            .await;
        assert_eq!(r.json()["bindings"][0]["members"][0], "user:a@example.com");
        let r = s
            .json(
                "POST",
                &format!("{base}:testIamPermissions"),
                &[],
                &json!({"permissions": ["cloudkms.keyRings.get"]}),
            )
            .await;
        assert_eq!(r.status, 200);
    }
    let r = s
        .json(
            "POST",
            &format!("{keys}?cryptoKeyId=k2&skipInitialVersionCreation=true"),
            &[],
            &json!({}),
        )
        .await;
    assert!(r.json().get("primary").is_none());
    assert_eq!(
        s.json(
            "GET",
            &format!("{keys}/k2/cryptoKeyVersions"),
            &[],
            &Value::Null
        )
        .await
        .json()["totalSize"],
        0
    );
}
