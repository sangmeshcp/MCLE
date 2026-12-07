// verifies(L1): ibm/clouddatabases: list_deployables, list_regions, get_deployment_info, create_database_user, update_user, delete_database_user
// verifies(L1): ibm/clouddatabases: get_connection, complete_connection, update_database_configuration, list_remotes, list_deployment_tasks, get_task
// verifies(L1): ibm/clouddatabases: list_deployment_backups, start_ondemand_backup, get_backup_info, get_pitr_data
// verifies(L1): ibm/clouddatabases: list_deployment_scaling_groups, get_default_scaling_groups, set_deployment_scaling_group
// verifies(L1): ibm/clouddatabases: get_autoscaling_conditions, set_autoscaling_conditions, get_allowlist, set_allowlist, add_allowlist_entry, delete_allowlist_entry
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_cloud_ibm::records::{NS, RESOURCE_INSTANCE};
use mcle_sdk::{SandboxId, Store};
use mcle_testkit::TestServer;
use serde_json::{json, Value};

const GUID: &str = "d0d0d0d0-0000-4000-8000-0000000000d1";
const CRN: &str = "crn:v1:bluemix:public:databases-for-postgresql:us-south:a/acct:d0d0d0d0-0000-4000-8000-0000000000d1::";
const H: &[(&str, &str)] = &[("host", "api.us-south.databases.cloud.ibm.com")];

fn enc(s: &str) -> String {
    s.replace(':', "%3A").replace('/', "%2F")
}

#[tokio::test]
async fn deployments() {
    let s = TestServer::start(|host| {
        let i = json!({"guid": GUID, "crn": CRN, "name": "pg", "resource_id": "databases-for-postgresql",
            "state": "active", "region_id": "us-south", "parameters": {"version": "15"}, "created_at": "2026-01-01T00:00:00Z"});
        Store::new(host.state.clone(), NS)
            .put(&SandboxId::default(), &format!("{}/{GUID}", RESOURCE_INSTANCE.key), &i)
            .unwrap();
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_clouddatabases::facade(host, &*a)], vec![a])
    })
    .await;
    let get = |p: String| {
        let s = &s;
        async move { s.json("GET", &p, H, &Value::Null).await }
    };
    let d = format!("/v5/ibm/deployments/{}", enc(CRN));

    let info = get(d.clone()).await;
    assert_eq!(info.status, 200, "{:?}", info.json());
    assert_eq!(info.json()["deployment"]["type"], "postgresql");
    assert_eq!(info.json()["deployment"]["version"], "15");
    assert_eq!(get("/v5/ibm/deployments/nope".into()).await.status, 404);
    let deployables = get("/v5/ibm/deployables".into()).await.json();
    assert!(deployables["deployables"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["type"] == "mysql"));
    assert!(get("/v5/ibm/regions".into()).await.json()["regions"]
        .to_string()
        .contains("us-south"));

    let conn = get(format!("{d}/users/database/admin/connections/public"))
        .await
        .json();
    let pg = &conn["connection"]["postgres"];
    assert_eq!(pg["authentication"]["username"], "admin");
    assert!(
        pg["composed"][0].as_str().unwrap().contains("$PASSWORD"),
        "{conn}"
    );
    let full = s
        .json(
            "POST",
            &format!("{d}/users/database/admin/connections/public"),
            H,
            &json!({"password": "pw"}),
        )
        .await
        .json();
    assert!(full["connection"]["postgres"]["composed"][0]
        .as_str()
        .unwrap()
        .starts_with("postgres://admin:pw@"));

    let users = format!("{d}/users/database");
    let t = s
        .json(
            "POST",
            &users,
            H,
            &json!({"user": {"username": "app", "password": "secretpw1234"}}),
        )
        .await;
    assert_eq!(t.status, 202);
    let task = t.json()["task"].clone();
    assert_eq!(task["status"], "completed");
    let one = get(format!(
        "/v5/ibm/tasks/{}",
        enc(task["id"].as_str().unwrap())
    ))
    .await;
    assert_eq!(one.json()["task"]["id"], task["id"]);
    assert_eq!(
        s.json(
            "POST",
            &users,
            H,
            &json!({"user": {"username": "app", "password": "x"}})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        s.json(
            "PATCH",
            &format!("{users}/app"),
            H,
            &json!({"user": {"password": "newpassword12"}})
        )
        .await
        .status,
        202
    );
    assert_eq!(
        get(format!("{users}/app/connections/public")).await.status,
        200
    );
    assert_eq!(
        s.json("DELETE", &format!("{users}/app"), H, &Value::Null)
            .await
            .status,
        202
    );
    assert_eq!(
        get(format!("{users}/app/connections/public")).await.status,
        404
    );
    assert_eq!(
        s.json("DELETE", &format!("{users}/admin"), H, &Value::Null)
            .await
            .status,
        400
    );

    let groups = get(format!("{d}/groups")).await.json();
    assert_eq!(groups["groups"][0]["members"]["allocation_count"], 2);
    let scale =
        json!({"group": {"memory": {"allocation_mb": 12288}, "members": {"allocation_count": 3}}});
    assert_eq!(
        s.json("PATCH", &format!("{d}/groups/member"), H, &scale)
            .await
            .status,
        202
    );
    let groups = get(format!("{d}/groups")).await.json();
    assert_eq!(groups["groups"][0]["memory"]["allocation_mb"], 12288);
    assert_eq!(groups["groups"][0]["count"], 3);
    let down = json!({"group": {"disk": {"allocation_mb": 1024}}});
    assert_eq!(
        s.json("PATCH", &format!("{d}/groups/member"), H, &down)
            .await
            .status,
        400
    );
    assert_eq!(
        get("/v5/ibm/deployment_types/mysql/groups".into())
            .await
            .json()["groups"][0]["count"],
        3
    );

    let auto = format!("{d}/groups/member/autoscaling");
    let set = json!({"autoscaling": {"disk": {"scalers": {"capacity": {"enabled": true}}}}});
    assert_eq!(s.json("PATCH", &auto, H, &set).await.status, 202);
    let a = get(auto).await.json();
    assert_eq!(
        a["autoscaling"]["disk"]["scalers"]["capacity"]["enabled"],
        true
    );
    assert_eq!(
        a["autoscaling"]["disk"]["scalers"]["capacity"]["free_space_less_than_percent"],
        10
    );

    let allow = format!("{d}/allowlists/ip_addresses");
    let entry = json!({"ip_address": {"address": "10.0.0.0/8", "description": "vpc"}});
    assert_eq!(s.json("POST", &allow, H, &entry).await.status, 202);
    assert_eq!(s.json("POST", &allow, H, &entry).await.status, 400);
    assert_eq!(
        get(allow.clone()).await.json()["ip_addresses"][0]["address"],
        "10.0.0.0/8"
    );
    assert_eq!(
        s.json("DELETE", &format!("{allow}/10.0.0.0%2F8"), H, &Value::Null)
            .await
            .status,
        202
    );
    let all = json!({"ip_addresses": [{"address": "1.2.3.4", "description": "a"}]});
    assert_eq!(s.json("PUT", &allow, H, &all).await.status, 202);
    assert_eq!(get(allow).await.json()["ip_addresses"], all["ip_addresses"]);

    let cfg = json!({"configuration": {"max_connections": 200}});
    assert_eq!(
        s.json("PATCH", &format!("{d}/configuration"), H, &cfg)
            .await
            .status,
        202
    );
    assert_eq!(
        get(format!("{d}/remotes")).await.json()["remotes"]["replicas"],
        json!([])
    );

    assert_eq!(
        s.json("POST", &format!("{d}/backups"), H, &Value::Null)
            .await
            .status,
        202
    );
    let backups = get(format!("{d}/backups")).await.json();
    let id = backups["backups"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        get(format!("/v5/ibm/backups/{}", enc(&id))).await.json()["backup"]["type"],
        "on_demand"
    );
    assert_eq!(
        get(format!("{d}/point_in_time_recovery_data")).await.json()["point_in_time_recovery_data"]
            ["earliest_point_in_time_recovery_time"],
        "2026-01-01T00:00:00Z"
    );
    let tasks = get(format!("{d}/tasks")).await.json();
    assert!(tasks["tasks"].as_array().unwrap().len() >= 8, "{tasks}");
}
