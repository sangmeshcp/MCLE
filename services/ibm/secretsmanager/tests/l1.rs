// verifies(L1): create_secret_group, list_secret_groups, get_secret_group, update_secret_group, delete_secret_group
// verifies(L1): create_secret, list_secrets, get_secret, get_secret_metadata, update_secret_metadata, delete_secret, get_secret_by_name_type
// verifies(L1): create_secret_version, list_secret_versions, get_secret_version, get_secret_version_metadata, update_secret_version_metadata
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_cloud_ibm::records::{NS, RESOURCE_INSTANCE};
use mcle_sdk::{SandboxId, Store};
use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const GUID: &str = "5e4d3c2b-0000-4000-8000-0000000005e0";
const HOST: &str = "5e4d3c2b-0000-4000-8000-0000000005e0.us-south.secrets-manager.appdomain.cloud";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let instance = json!({"guid": GUID, "resource_id": "secrets-manager", "state": "active", "region_id": "us-south"});
        Store::new(host.state.clone(), NS)
            .put(&SandboxId::default(), &format!("{}/{GUID}", RESOURCE_INSTANCE.key), &instance)
            .unwrap();
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_secretsmanager::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, path, &[("host", HOST)], &body).await
}

async fn ok(s: &TestServer, method: &str, path: &str, body: Value) -> Value {
    let r = call(s, method, path, body).await;
    assert!(r.status < 300, "{method} {path}: {} {}", r.status, r.text());
    if r.status == 204 {
        Value::Null
    } else {
        r.json()
    }
}

#[tokio::test]
async fn groups_and_secrets() {
    let s = server().await;
    let other = s
        .json(
            "GET",
            "/api/v2/secret_groups",
            &[(
                "host",
                "0f0f0f0f-0000-4000-8000-000000000000.us-south.secrets-manager.appdomain.cloud",
            )],
            &Value::Null,
        )
        .await;
    assert_eq!(other.status, 404);

    let g = ok(
        &s,
        "POST",
        "/api/v2/secret_groups",
        json!({"name": "apps", "description": "d"}),
    )
    .await;
    let gid = g["id"].as_str().unwrap().to_string();
    assert_eq!(
        call(&s, "POST", "/api/v2/secret_groups", json!({"name": "APPS"}))
            .await
            .status,
        409
    );
    assert_eq!(
        ok(&s, "GET", "/api/v2/secret_groups", Value::Null).await["total_count"],
        2
    );
    assert_eq!(
        ok(
            &s,
            "PATCH",
            &format!("/api/v2/secret_groups/{gid}"),
            json!({"description": "d2"})
        )
        .await["description"],
        "d2"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/api/v2/secret_groups/{gid}"),
            Value::Null
        )
        .await["name"],
        "apps"
    );

    let a = ok(
        &s,
        "POST",
        "/api/v2/secrets",
        json!({"secret_type": "arbitrary", "name": "token", "secret_group_id": gid,
        "payload": "v1", "labels": ["x"], "version_custom_metadata": {"build": "1"}}),
    )
    .await;
    let aid = a["id"].as_str().unwrap().to_string();
    assert_eq!(a["payload"], "v1");
    assert_eq!(call(&s, "POST", "/api/v2/secrets", json!({"secret_type": "arbitrary", "name": "token", "secret_group_id": gid, "payload": "x"})).await.status, 409);
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/secrets",
            json!({"secret_type": "arbitrary", "name": "nopay"})
        )
        .await
        .status,
        400
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/api/v2/secret_groups/{gid}"),
            Value::Null
        )
        .await
        .status,
        409
    );

    let meta = ok(
        &s,
        "GET",
        &format!("/api/v2/secrets/{aid}/metadata"),
        Value::Null,
    )
    .await;
    assert!(meta.get("payload").is_none());
    assert_eq!(meta["downloaded"], false);
    assert_eq!(
        ok(&s, "GET", &format!("/api/v2/secrets/{aid}"), Value::Null).await["payload"],
        "v1"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/api/v2/secrets/{aid}/metadata"),
            Value::Null
        )
        .await["downloaded"],
        true
    );
    let upd = ok(
        &s,
        "PATCH",
        &format!("/api/v2/secrets/{aid}/metadata"),
        json!({"description": "api token"}),
    )
    .await;
    assert_eq!(upd["description"], "api token");
    assert_eq!(
        call(
            &s,
            "PATCH",
            &format!("/api/v2/secrets/{aid}/metadata"),
            json!({"rotation": {"auto_rotate": true}})
        )
        .await
        .status,
        400
    );
    let by_name = ok(
        &s,
        "GET",
        "/api/v2/secret_groups/apps/secret_types/arbitrary/secrets/token",
        Value::Null,
    )
    .await;
    assert_eq!(by_name["id"], aid.as_str());

    let v2 = ok(
        &s,
        "POST",
        &format!("/api/v2/secrets/{aid}/versions"),
        json!({"payload": "v2"}),
    )
    .await;
    assert_eq!(v2["alias"], "current");
    assert_eq!(
        ok(&s, "GET", &format!("/api/v2/secrets/{aid}"), Value::Null).await["payload"],
        "v2"
    );
    let prev = ok(
        &s,
        "GET",
        &format!("/api/v2/secrets/{aid}/versions/previous"),
        Value::Null,
    )
    .await;
    assert_eq!(prev["payload"], "v1");
    assert_eq!(prev["version_custom_metadata"]["build"], "1");
    let vm = ok(
        &s,
        "PATCH",
        &format!("/api/v2/secrets/{aid}/versions/current/metadata"),
        json!({"version_custom_metadata": {"build": "2"}}),
    )
    .await;
    assert_eq!(vm["version_custom_metadata"]["build"], "2");
    let cur = ok(
        &s,
        "GET",
        &format!("/api/v2/secrets/{aid}/versions/current/metadata"),
        Value::Null,
    )
    .await;
    assert!(cur.get("payload").is_none());
    assert_eq!(cur["id"], v2["id"]);
    let vs = ok(
        &s,
        "GET",
        &format!("/api/v2/secrets/{aid}/versions"),
        Value::Null,
    )
    .await;
    assert_eq!(vs["total_count"], 2);
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/api/v2/secrets/{aid}/metadata"),
            Value::Null
        )
        .await["versions_total"],
        2
    );

    let up = ok(
        &s,
        "POST",
        "/api/v2/secrets",
        json!({"secret_type": "username_password", "name": "db", "username": "admin"}),
    )
    .await;
    assert_eq!(up["password"].as_str().unwrap().len(), 32);
    assert_eq!(up["rotation"]["auto_rotate"], false);
    assert_eq!(up["secret_group_id"], "default");
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/secrets",
            json!({"secret_type": "private_cert", "name": "c"})
        )
        .await
        .status,
        501
    );

    let list = ok(
        &s,
        "GET",
        &format!("/api/v2/secrets?groups={gid}"),
        Value::Null,
    )
    .await;
    assert_eq!(list["total_count"], 1);
    assert_eq!(
        ok(
            &s,
            "GET",
            "/api/v2/secrets?secret_types=username_password",
            Value::Null
        )
        .await["secrets"][0]["name"],
        "db"
    );

    ok(&s, "DELETE", &format!("/api/v2/secrets/{aid}"), Value::Null).await;
    assert_eq!(
        call(&s, "GET", &format!("/api/v2/secrets/{aid}"), Value::Null)
            .await
            .status,
        404
    );
    ok(
        &s,
        "DELETE",
        &format!("/api/v2/secret_groups/{gid}"),
        Value::Null,
    )
    .await;
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("/api/v2/secret_groups/{gid}"),
            Value::Null
        )
        .await
        .status,
        404
    );
}
