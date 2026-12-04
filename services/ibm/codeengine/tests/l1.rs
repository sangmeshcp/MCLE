// verifies(L1): create_project, list_projects, get_project, delete_project
// verifies(L1): create_app, list_apps, get_app, update_app, delete_app
// verifies(L1): create_job, list_jobs, get_job, update_job, delete_job
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "api.us-south.codeengine.cloud.ibm.com")];

async fn call(
    s: &TestServer,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: Value,
) -> TestResponse {
    let mut h = H.to_vec();
    h.extend_from_slice(extra);
    s.json(method, path, &h, &body).await
}

#[tokio::test]
async fn projects_apps_jobs() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_codeengine::facade(host, &*a)], vec![a])
    })
    .await;
    let p = call(&s, "POST", "/v2/projects", &[], json!({"name": "proj"})).await;
    assert_eq!(p.status, 202);
    let p = p.json();
    let pid = p["id"].as_str().unwrap().to_string();
    assert_eq!(p["status"], "active");
    assert_eq!(
        call(&s, "POST", "/v2/projects", &[], json!({"name": "proj"}))
            .await
            .status,
        409
    );
    assert_eq!(
        call(&s, "GET", "/v2/projects", &[], Value::Null)
            .await
            .json()["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        call(&s, "GET", &format!("/v2/projects/{pid}"), &[], Value::Null)
            .await
            .json()["name"],
        "proj"
    );
    let other = s
        .json(
            "GET",
            &format!("/v2/projects/{pid}"),
            &[("host", "api.eu-de.codeengine.cloud.ibm.com")],
            &Value::Null,
        )
        .await;
    assert_eq!(other.status, 404);

    let apps = format!("/v2/projects/{pid}/apps");
    assert_eq!(
        call(
            &s,
            "POST",
            &apps,
            &[],
            json!({"name": "Bad_Name", "image_reference": "icr.io/x"})
        )
        .await
        .status,
        400
    );
    let app = call(
        &s,
        "POST",
        &apps,
        &[],
        json!({"name": "web", "image_reference": "icr.io/codeengine/helloworld"}),
    )
    .await;
    assert_eq!(app.status, 202);
    let etag = app.header("etag").unwrap().to_string();
    let app = app.json();
    assert_eq!(app["status"], "ready");
    assert_eq!(app["scale_max_instances"], 10);
    assert!(app["endpoint"]
        .as_str()
        .unwrap()
        .starts_with("https://web."));
    assert_eq!(
        call(
            &s,
            "POST",
            &apps,
            &[],
            json!({"name": "web", "image_reference": "icr.io/x"})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        call(
            &s,
            "PATCH",
            &format!("{apps}/web"),
            &[("if-match", "stale")],
            json!({"scale_max_instances": 3})
        )
        .await
        .status,
        412
    );
    let up = call(
        &s,
        "PATCH",
        &format!("{apps}/web"),
        &[("if-match", &etag)],
        json!({"scale_max_instances": 3}),
    )
    .await;
    assert_eq!(up.status, 200);
    assert_ne!(up.header("etag").unwrap(), etag);
    assert_eq!(
        up.json()["status_details"]["latest_ready_revision"],
        "web-00002"
    );
    let got = call(&s, "GET", &format!("{apps}/web"), &[], Value::Null).await;
    assert_eq!(got.json()["scale_max_instances"], 3);
    assert_eq!(
        call(&s, "GET", &apps, &[], Value::Null).await.json()["apps"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let jobs = format!("/v2/projects/{pid}/jobs");
    let job = call(
        &s,
        "POST",
        &jobs,
        &[],
        json!({"name": "batch", "image_reference": "icr.io/x", "scale_array_spec": "0-2"}),
    )
    .await;
    assert_eq!(job.status, 201);
    assert_eq!(job.json()["run_mode"], "task");
    assert_eq!(
        call(
            &s,
            "PATCH",
            &format!("{jobs}/batch"),
            &[],
            json!({"scale_retry_limit": 1})
        )
        .await
        .json()["scale_retry_limit"],
        1
    );
    assert_eq!(
        call(&s, "GET", &format!("{jobs}/batch"), &[], Value::Null)
            .await
            .json()["scale_array_spec"],
        "0-2"
    );
    assert_eq!(
        call(&s, "GET", &jobs, &[], Value::Null).await.json()["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        call(&s, "DELETE", &format!("{jobs}/batch"), &[], Value::Null)
            .await
            .status,
        202
    );
    assert_eq!(
        call(&s, "GET", &format!("{jobs}/batch"), &[], Value::Null)
            .await
            .status,
        404
    );

    assert_eq!(
        call(&s, "DELETE", &format!("{apps}/web"), &[], Value::Null)
            .await
            .status,
        202
    );
    call(
        &s,
        "POST",
        &apps,
        &[],
        json!({"name": "web2", "image_reference": "icr.io/x"}),
    )
    .await;
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/v2/projects/{pid}"),
            &[],
            Value::Null
        )
        .await
        .status,
        202
    );
    assert_eq!(
        call(&s, "GET", &format!("/v2/projects/{pid}"), &[], Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        call(&s, "GET", &format!("{apps}/web2"), &[], Value::Null)
            .await
            .status,
        404
    );
}
