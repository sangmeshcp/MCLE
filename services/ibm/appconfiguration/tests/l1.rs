// verifies(L1): list_environments, create_environment, get_environment, update_environment, delete_environment
// verifies(L1): list_collections, create_collection, get_collection, update_collection, delete_collection
// verifies(L1): list_segments, create_segment, get_segment, update_segment, delete_segment
// verifies(L1): list_features, create_feature, get_feature, update_feature, update_feature_values, toggle_feature, delete_feature
// verifies(L1): list_properties, create_property, get_property, update_property, update_property_values, delete_property
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "us-south.apprapp.cloud.ibm.com")];
const BASE: &str = "/apprapp/feature/v1/instances/0f1e2d3c-0000-4000-8000-000000000001";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{BASE}{path}"), H, &body).await
}

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (
            vec![mcle_svc_ibm_appconfiguration::facade(host, &*a)],
            vec![a],
        )
    })
    .await
}

#[tokio::test]
async fn environments_collections_segments() {
    let s = server().await;
    let envs = call(&s, "GET", "/environments", Value::Null).await.json();
    assert_eq!(envs["environments"][0]["environment_id"], "dev");
    let prod = call(
        &s,
        "POST",
        "/environments",
        json!({"name": "Prod", "environment_id": "prod", "color_code": "#ff0000"}),
    )
    .await;
    assert_eq!(prod.status, 201);
    assert!(prod.json()["href"]
        .as_str()
        .unwrap()
        .ends_with("/environments/prod"));
    let dup = call(
        &s,
        "POST",
        "/environments",
        json!({"name": "Prod", "environment_id": "prod"}),
    )
    .await;
    assert_eq!(dup.status, 409);
    let up = call(
        &s,
        "PUT",
        "/environments/prod",
        json!({"description": "live"}),
    )
    .await;
    assert_eq!(up.json()["description"], "live");
    assert_eq!(
        call(&s, "GET", "/environments/prod", Value::Null)
            .await
            .json()["color_code"],
        "#ff0000"
    );

    let c = call(
        &s,
        "POST",
        "/collections",
        json!({"name": "Web", "collection_id": "web", "tags": "ui"}),
    )
    .await;
    assert_eq!(c.status, 201);
    call(&s, "PUT", "/collections/web", json!({"name": "Website"})).await;
    assert_eq!(
        call(&s, "GET", "/collections?tags=ui", Value::Null)
            .await
            .json()["collections"][0]["name"],
        "Website"
    );

    let seg = json!({"name": "Beta", "segment_id": "beta", "rules": [{"attribute_name": "email", "operator": "endsWith", "values": ["@example.com"]}]});
    assert_eq!(call(&s, "POST", "/segments", seg).await.status, 201);
    assert_eq!(
        call(
            &s,
            "POST",
            "/segments",
            json!({"name": "x", "segment_id": "x"})
        )
        .await
        .status,
        400
    );
    call(
        &s,
        "PUT",
        "/segments/beta",
        json!({"description": "testers"}),
    )
    .await;
    let list = call(&s, "GET", "/segments", Value::Null).await.json();
    assert_eq!(list["total_count"], 1);
    assert_eq!(list["segments"][0]["description"], "testers");
    assert_eq!(
        call(&s, "GET", "/segments/beta", Value::Null).await.json()["rules"][0]["operator"],
        "endsWith"
    );

    assert_eq!(
        call(&s, "DELETE", "/segments/beta", Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "DELETE", "/collections/web", Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "GET", "/collections/web", Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        call(&s, "DELETE", "/environments/prod", Value::Null)
            .await
            .status,
        204
    );
}

#[tokio::test]
async fn features_and_properties_span_environments() {
    let s = server().await;
    call(
        &s,
        "POST",
        "/environments",
        json!({"name": "Prod", "environment_id": "prod"}),
    )
    .await;
    call(
        &s,
        "POST",
        "/collections",
        json!({"name": "Web", "collection_id": "web"}),
    )
    .await;
    call(&s, "POST", "/segments", json!({"name": "Beta", "segment_id": "beta", "rules": [{"attribute_name": "plan", "operator": "is", "values": ["beta"]}]})).await;

    let bad = call(&s, "POST", "/environments/dev/features", json!({"name": "Dark", "feature_id": "dark", "type": "BOOLEAN", "enabled_value": "yes", "disabled_value": false})).await;
    assert_eq!(bad.status, 400);
    let missing = call(&s, "POST", "/environments/dev/features", json!({"name": "Dark", "feature_id": "dark", "type": "BOOLEAN", "enabled_value": true, "disabled_value": false, "collections": [{"collection_id": "nope"}]})).await;
    assert_eq!(missing.status, 404);
    let f = call(&s, "POST", "/environments/dev/features", json!({
        "name": "Dark", "feature_id": "dark", "type": "BOOLEAN", "enabled_value": true, "disabled_value": false,
        "enabled": true, "tags": "ui", "collections": [{"collection_id": "web"}],
        "segment_rules": [{"rules": [{"segments": ["beta"]}], "value": true, "order": 1}],
    }))
    .await;
    assert_eq!(f.status, 201);
    let f = f.json();
    assert_eq!(f["segment_exists"], true);
    assert_eq!(f["rollout_percentage"], 100);
    let in_prod = call(&s, "GET", "/environments/prod/features/dark", Value::Null)
        .await
        .json();
    assert_eq!(in_prod["enabled"], false);
    assert_eq!(in_prod["name"], "Dark");

    let t = call(
        &s,
        "PUT",
        "/environments/prod/features/dark/toggle",
        json!({"enabled": true}),
    )
    .await;
    assert_eq!(t.json()["enabled"], true);
    let v = call(
        &s,
        "PATCH",
        "/environments/dev/features/dark",
        json!({"name": "Dark mode", "disabled_value": true}),
    )
    .await
    .json();
    assert_eq!(
        (v["name"].clone(), v["disabled_value"].clone()),
        (json!("Dark mode"), json!(true))
    );
    assert_eq!(
        call(&s, "GET", "/environments/prod/features/dark", Value::Null)
            .await
            .json()["name"],
        "Dark mode"
    );
    let typed = call(
        &s,
        "PUT",
        "/environments/dev/features/dark",
        json!({"type": "STRING"}),
    )
    .await;
    assert_eq!(typed.status, 400);
    let put = call(
        &s,
        "PUT",
        "/environments/dev/features/dark",
        json!({"enabled": false, "collections": []}),
    )
    .await
    .json();
    assert_eq!(put["enabled"], false);
    assert_eq!(
        call(&s, "DELETE", "/segments/beta", Value::Null)
            .await
            .status,
        400
    );
    let listed = call(
        &s,
        "GET",
        "/environments/dev/features?tags=ui&limit=1",
        Value::Null,
    )
    .await
    .json();
    assert_eq!(listed["total_count"], 1);
    assert_eq!(listed["features"][0]["feature_id"], "dark");

    let p = call(&s, "POST", "/environments/dev/properties", json!({
        "name": "Limits", "property_id": "limits", "type": "STRING", "format": "JSON", "value": {"rps": 10},
        "collections": [{"collection_id": "web"}],
    }))
    .await;
    assert_eq!(p.status, 201);
    let p = call(
        &s,
        "PATCH",
        "/environments/prod/properties/limits",
        json!({"value": {"rps": 99}}),
    )
    .await
    .json();
    assert_eq!(p["value"]["rps"], 99);
    assert_eq!(
        call(
            &s,
            "GET",
            "/environments/dev/properties/limits",
            Value::Null
        )
        .await
        .json()["value"]["rps"],
        10
    );
    let bad = call(
        &s,
        "PUT",
        "/environments/dev/properties/limits",
        json!({"value": "text"}),
    )
    .await;
    assert_eq!(bad.status, 400);
    call(
        &s,
        "PUT",
        "/environments/dev/properties/limits",
        json!({"description": "quota"}),
    )
    .await;
    let props = call(
        &s,
        "GET",
        "/environments/dev/properties?collections=web",
        Value::Null,
    )
    .await
    .json();
    assert_eq!(props["properties"][0]["description"], "quota");
    let web = call(
        &s,
        "GET",
        "/collections/web?expand=true&include=properties",
        Value::Null,
    )
    .await
    .json();
    assert_eq!(web["properties_count"], 1);
    assert_eq!(web["properties"][0]["property_id"], "limits");

    assert_eq!(
        call(
            &s,
            "DELETE",
            "/environments/dev/properties/limits",
            Value::Null
        )
        .await
        .status,
        204
    );
    assert_eq!(
        call(
            &s,
            "GET",
            "/environments/prod/properties/limits",
            Value::Null
        )
        .await
        .status,
        404
    );
    assert_eq!(
        call(&s, "DELETE", "/environments/dev/features/dark", Value::Null)
            .await
            .status,
        204
    );
}
