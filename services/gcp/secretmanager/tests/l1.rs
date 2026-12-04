// verifies(L1): projects.secrets.create, projects.secrets.get, projects.secrets.list, projects.secrets.patch, projects.secrets.delete
// verifies(L1): projects.locations.secrets.create, projects.locations.secrets.get, projects.locations.secrets.list, projects.locations.secrets.patch, projects.locations.secrets.delete
// verifies(L1): projects.secrets.addVersion, projects.secrets.versions.get, projects.secrets.versions.access, projects.secrets.versions.list, projects.secrets.versions.disable, projects.secrets.versions.enable, projects.secrets.versions.destroy
// verifies(L1): projects.locations.secrets.addVersion, projects.locations.secrets.versions.get, projects.locations.secrets.versions.access, projects.locations.secrets.versions.list, projects.locations.secrets.versions.disable, projects.locations.secrets.versions.enable, projects.locations.secrets.versions.destroy
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

#[tokio::test]
async fn lifecycle() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_secretmanager::facade(host, &*a)], vec![a])
    })
    .await;
    let r = s
        .json(
            "POST",
            "/v1/projects/p/secrets?secretId=s1",
            &[],
            &json!({"labels": {"a": "b"}}),
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["name"], "projects/p/secrets/s1");
    assert!(r.json()["createTime"].is_string());

    let p = s
        .json(
            "PATCH",
            "/v1/projects/p/secrets/s1?updateMask=labels",
            &[],
            &json!({"labels": {"x": "y"}}),
        )
        .await
        .json();
    assert_eq!(p["labels"], json!({"x": "y"}));

    let l = s
        .json("GET", "/v1/projects/p/secrets", &[], &Value::Null)
        .await
        .json();
    assert_eq!(l["secrets"].as_array().unwrap().len(), 1);
    assert_eq!(l["totalSize"], 1);

    let dup = s
        .json(
            "POST",
            "/v1/projects/p/secrets?secretId=s1",
            &[],
            &json!({}),
        )
        .await;
    assert_eq!(
        (dup.status, dup.json()["error"]["status"].clone()),
        (409, json!("ALREADY_EXISTS"))
    );

    assert_eq!(
        s.json("DELETE", "/v1/projects/p/secrets/s1", &[], &Value::Null)
            .await
            .json(),
        json!({})
    );
    let nf = s
        .json("GET", "/v1/projects/p/secrets/s1", &[], &Value::Null)
        .await;
    assert_eq!(
        (nf.status, nf.json()["error"]["status"].clone()),
        (404, json!("NOT_FOUND"))
    );
}

#[tokio::test]
async fn regional_secrets_are_separate_from_global() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_secretmanager::facade(host, &*a)], vec![a])
    })
    .await;
    let base = "/v1/projects/p/locations/us-east1/secrets";
    let r = s
        .json("POST", &format!("{base}?secretId=r1"), &[], &json!({}))
        .await;
    assert_eq!(r.json()["name"], "projects/p/locations/us-east1/secrets/r1");
    assert_eq!(
        s.json("GET", &format!("{base}/r1"), &[], &Value::Null)
            .await
            .status,
        200
    );
    let p = s
        .json(
            "PATCH",
            &format!("{base}/r1?updateMask=labels"),
            &[],
            &json!({"labels": {"k": "v"}}),
        )
        .await;
    assert_eq!(p.json()["labels"], json!({"k": "v"}));
    assert_eq!(
        s.json("GET", base, &[], &Value::Null).await.json()["totalSize"],
        1
    );
    assert_eq!(
        s.json("GET", "/v1/projects/p/secrets", &[], &Value::Null)
            .await
            .json()["totalSize"],
        0
    );
    assert_eq!(
        s.json("DELETE", &format!("{base}/r1"), &[], &Value::Null)
            .await
            .status,
        200
    );
    assert_eq!(
        s.json("GET", &format!("{base}/r1"), &[], &Value::Null)
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn responses_decode_into_generated_shapes() {
    use mcle_svc_gcp_secretmanager::gen::shapes::{ListSecretsResponse, Secret};
    let s = TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_secretmanager::facade(host, &*a)], vec![a])
    })
    .await;
    let body = serde_json::to_value(Secret {
        labels: Some([("a".to_string(), "b".to_string())].into()),
        ..Default::default()
    })
    .unwrap();
    let r = s
        .json("POST", "/v1/projects/t/secrets?secretId=s", &[], &body)
        .await;
    let sec: Secret = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(sec.name.as_deref(), Some("projects/t/secrets/s"));
    let l: ListSecretsResponse = serde_json::from_slice(
        &s.json("GET", "/v1/projects/t/secrets", &[], &Value::Null)
            .await
            .body,
    )
    .unwrap();
    assert_eq!(l.total_size, Some(1));
    assert_eq!(l.secrets.unwrap()[0].labels.as_ref().unwrap()["a"], "b");
}

#[tokio::test]
async fn versions() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_secretmanager::facade(host, &*a)], vec![a])
    })
    .await;
    for base in ["/v1/projects/p", "/v1/projects/p/locations/us-east1"] {
        let call = |m: &'static str, path: String, body: Value| {
            let s = &s;
            async move { s.json(m, &path, &[], &body).await }
        };
        let add = format!("{base}/secrets/s1:addVersion");
        let v = format!("{base}/secrets/s1/versions");
        assert_eq!(
            call("POST", add.clone(), json!({"payload": {"data": "YQ=="}}))
                .await
                .status,
            404
        );
        call("POST", format!("{base}/secrets?secretId=s1"), json!({})).await;
        let r = call("POST", add.clone(), json!({"payload": {"data": "YQ=="}})).await;
        assert_eq!(r.status, 200);
        assert!(r.json()["name"]
            .as_str()
            .unwrap()
            .ends_with("/secrets/s1/versions/1"));
        assert!(r.json().get("payload").is_none());
        call("POST", add, json!({"payload": {"data": "Yg=="}})).await;

        let r = call("GET", format!("{v}/latest:access"), Value::Null).await;
        assert_eq!(r.json()["payload"]["data"], "Yg==", "{}", r.json());
        assert_eq!(
            call("GET", format!("{v}/1"), Value::Null).await.json()["state"],
            "ENABLED"
        );
        let r = call("POST", format!("{v}/2:disable"), json!({})).await;
        assert_eq!(r.json()["state"], "DISABLED");
        // `latest` is the newest version, whatever its state.
        let r = call("GET", format!("{v}/latest:access"), Value::Null).await;
        assert_eq!(r.status, 400);
        assert_eq!(r.json()["error"]["status"], "FAILED_PRECONDITION");
        assert_eq!(
            call("GET", format!("{v}/2:access"), Value::Null)
                .await
                .status,
            400
        );
        call("POST", format!("{v}/2:enable"), json!({})).await;
        let r = call("POST", format!("{v}/1:destroy"), json!({})).await;
        assert_eq!(r.json()["state"], "DESTROYED");
        assert!(r.json()["destroyTime"].is_string());
        let l = call("GET", v.clone(), Value::Null).await.json();
        assert_eq!(l["totalSize"], 2);
        assert_eq!(l["versions"][0]["state"], "ENABLED");

        call("DELETE", format!("{base}/secrets/s1"), Value::Null).await;
        call("POST", format!("{base}/secrets?secretId=s1"), json!({})).await;
        assert_eq!(call("GET", v, Value::Null).await.json()["totalSize"], 0);
    }
}

#[tokio::test]
async fn versions_from_old_snapshots_are_kept() {
    use mcle_engine_crud::CrudEngine;
    use mcle_sdk::{CrudTarget, SandboxId};
    let s = TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_secretmanager::facade(host, &*a)], vec![a])
    })
    .await;
    s.json(
        "POST",
        "/v1/projects/p/secrets?secretId=old",
        &[],
        &json!({}),
    )
    .await;
    let crud = CrudEngine::new(s.gateway().host());
    let secret = "projects/p/secrets/old";
    for (n, state, data) in [("1", "DESTROYED", None), ("2", "ENABLED", Some("YQ=="))] {
        let mut body = json!({"name": format!("{secret}/versions/{n}"), "createTime": "2026-01-01T00:00:00Z", "state": state, "etag": "\"e\""});
        if let Some(d) = data {
            body["payload"] = json!({"data": d});
        }
        let t = CrudTarget {
            id: format!("{secret}/versions/{n}"),
            name: n.into(),
            parent: secret.into(),
        };
        crud.create(&SandboxId::default(), "secret_version", &t, body)
            .unwrap();
    }
    let v = format!("/v1/{secret}/versions");
    let r = s
        .json("GET", &format!("{v}/latest:access"), &[], &Value::Null)
        .await;
    assert_eq!(r.json()["payload"]["data"], "YQ==", "{}", r.json());
    let r = s.json("GET", &format!("{v}/1"), &[], &Value::Null).await;
    assert_eq!(r.json()["state"], "DESTROYED");
    let r = s
        .json(
            "POST",
            &format!("/v1/{secret}:addVersion"),
            &[],
            &json!({"payload": {"data": "Yg=="}}),
        )
        .await;
    assert!(r.json()["name"].as_str().unwrap().ends_with("/versions/3"));
    assert!(crud
        .list(&SandboxId::default(), "secret_version", secret)
        .is_empty());
}
