#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/web: CheckNameAvailability, WebApps_CreateOrUpdate, WebApps_Get, WebApps_Update, WebApps_List, WebApps_ListByResourceGroup, WebApps_Delete, WebApps_Start, WebApps_Stop, WebApps_Restart, WebApps_GetConfiguration, WebApps_CreateOrUpdateConfiguration, WebApps_UpdateConfiguration, WebApps_ListApplicationSettings, WebApps_UpdateApplicationSettings, WebApps_ListConnectionStrings, WebApps_UpdateConnectionStrings, WebApps_GetAuthSettings, WebApps_UpdateAuthSettings, WebApps_GetAuthSettingsV2, WebApps_UpdateAuthSettingsV2, WebApps_GetBackupConfiguration, WebApps_UpdateBackupConfiguration, WebApps_DeleteBackupConfiguration, WebApps_GetDiagnosticLogsConfiguration, WebApps_UpdateDiagnosticLogsConfig, WebApps_ListSlotConfigurationNames, WebApps_UpdateSlotConfigurationNames, WebApps_ListAzureStorageAccounts, WebApps_UpdateAzureStorageAccounts, WebApps_ListPublishingCredentials, WebApps_GetFtpAllowed, WebApps_UpdateFtpAllowed, WebApps_GetScmAllowed, WebApps_UpdateScmAllowed, WebApps_DeleteSwiftVirtualNetwork

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2023-12-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn sites_and_their_settings() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_web::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let check = format!("{SUB}/providers/Microsoft.Web/checknameavailability");
    let r = call(
        &s,
        "POST",
        &check,
        json!({"name": "app1", "type": "Microsoft.Web/sites"}),
    )
    .await;
    assert_eq!(r.json()["nameAvailable"], true);

    let site = format!("{SUB}/resourceGroups/rg/providers/Microsoft.Web/sites/app1");
    let r = call(&s, "PUT", &site, json!({"location": "eastus", "kind": "app,linux", "properties": {
        "serverFarmId": "/x/plan", "siteConfig": {"alwaysOn": true, "linuxFxVersion": "NODE|20-lts",
            "appSettings": [{"name": "A", "value": "1"}],
            "connectionStrings": [{"name": "db", "connectionString": "Server=x", "type": "SQLAzure"}]}}})).await;
    assert_eq!(r.status, 200);
    let p = &r.json()["properties"];
    assert_eq!(p["defaultHostName"], "app1.azurewebsites.net");
    assert_eq!(p["reserved"], true);
    assert_eq!(p["siteConfig"]["alwaysOn"], true);
    assert!(p["siteConfig"].get("appSettings").is_none());
    assert_eq!(
        call(&s, "POST", &check, json!({"name": "APP1"}))
            .await
            .json()["nameAvailable"],
        false
    );

    let web = format!("{site}/config/web");
    let r = call(&s, "GET", &web, Value::Null).await.json();
    assert_eq!(r["properties"]["linuxFxVersion"], "NODE|20-lts");
    assert_eq!(r["properties"]["minTlsVersion"], "1.2");
    let r = call(
        &s,
        "PATCH",
        &web,
        json!({"properties": {"http20Enabled": true}}),
    )
    .await;
    assert_eq!(r.json()["properties"]["http20Enabled"], true);
    assert_eq!(r.json()["properties"]["alwaysOn"], true);
    let r = call(&s, "PUT", &web, json!({"properties": {"alwaysOn": false}})).await;
    assert_eq!(r.json()["properties"]["alwaysOn"], false);

    let r = call(
        &s,
        "POST",
        &format!("{site}/config/appsettings/list"),
        Value::Null,
    )
    .await;
    assert_eq!(r.json()["properties"]["A"], "1");
    call(
        &s,
        "PUT",
        &format!("{site}/config/appsettings"),
        json!({"properties": {"B": "2"}}),
    )
    .await;
    let r = call(
        &s,
        "POST",
        &format!("{site}/config/appsettings/list"),
        Value::Null,
    )
    .await;
    assert_eq!(r.json()["properties"], json!({"B": "2"}));
    let r = call(
        &s,
        "POST",
        &format!("{site}/config/connectionstrings/list"),
        Value::Null,
    )
    .await;
    assert_eq!(r.json()["properties"]["db"]["type"], "SQLAzure");
    call(
        &s,
        "PUT",
        &format!("{site}/config/connectionstrings"),
        json!({"properties": {}}),
    )
    .await;
    let r = call(
        &s,
        "POST",
        &format!("{site}/config/connectionstrings/list"),
        Value::Null,
    )
    .await;
    assert_eq!(r.json()["properties"], json!({}));

    for (read, write, method, field, value) in [
        (
            "config/authsettings/list",
            "config/authsettings",
            "POST",
            "enabled",
            json!(true),
        ),
        (
            "config/authsettingsV2/list",
            "config/authsettingsV2",
            "GET",
            "platform",
            json!({"enabled": true}),
        ),
        (
            "config/logs",
            "config/logs",
            "GET",
            "detailedErrorMessages",
            json!({"enabled": true}),
        ),
        (
            "config/slotConfigNames",
            "config/slotConfigNames",
            "GET",
            "appSettingNames",
            json!(["A"]),
        ),
        (
            "config/azurestorageaccounts/list",
            "config/azurestorageaccounts",
            "POST",
            "share",
            json!({"type": "AzureFiles"}),
        ),
        (
            "basicPublishingCredentialsPolicies/ftp",
            "basicPublishingCredentialsPolicies/ftp",
            "GET",
            "allow",
            json!(false),
        ),
        (
            "basicPublishingCredentialsPolicies/scm",
            "basicPublishingCredentialsPolicies/scm",
            "GET",
            "allow",
            json!(false),
        ),
    ] {
        let before = call(&s, method, &format!("{site}/{read}"), Value::Null).await;
        assert_eq!(before.status, 200, "{read}");
        let r = call(
            &s,
            "PUT",
            &format!("{site}/{write}"),
            json!({"properties": {field: value}}),
        )
        .await;
        assert_eq!(r.status, 200, "{write}");
        assert_eq!(
            call(&s, method, &format!("{site}/{read}"), Value::Null)
                .await
                .json()["properties"][field],
            value,
            "{read}"
        );
    }

    let backup = format!("{site}/config/backup");
    assert_eq!(
        call(&s, "POST", &format!("{backup}/list"), Value::Null)
            .await
            .status,
        404
    );
    call(
        &s,
        "PUT",
        &backup,
        json!({"properties": {"enabled": true, "storageAccountUrl": "https://x"}}),
    )
    .await;
    assert_eq!(
        call(&s, "POST", &format!("{backup}/list"), Value::Null)
            .await
            .json()["properties"]["enabled"],
        true
    );
    assert_eq!(call(&s, "DELETE", &backup, Value::Null).await.status, 200);
    assert_eq!(
        call(&s, "POST", &format!("{backup}/list"), Value::Null)
            .await
            .status,
        404
    );

    let creds = call(
        &s,
        "POST",
        &format!("{site}/config/publishingcredentials/list"),
        Value::Null,
    )
    .await;
    assert_eq!(creds.json()["properties"]["publishingUserName"], "$app1");
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("{site}/networkConfig/virtualNetwork"),
            Value::Null
        )
        .await
        .status,
        200
    );

    for (action, state) in [
        ("stop", "Stopped"),
        ("start", "Running"),
        ("restart", "Running"),
    ] {
        assert_eq!(
            call(&s, "POST", &format!("{site}/{action}"), Value::Null)
                .await
                .status,
            200
        );
        assert_eq!(
            call(&s, "GET", &site, Value::Null).await.json()["properties"]["state"],
            state
        );
    }
    let r = call(
        &s,
        "PATCH",
        &site,
        json!({"properties": {"httpsOnly": true}}),
    )
    .await;
    assert_eq!(r.json()["properties"]["httpsOnly"], true);
    for list in [
        format!("{SUB}/providers/Microsoft.Web/sites"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.Web/sites"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, Value::Null).await.json()["value"][0]["name"],
            "app1"
        );
    }
    assert_eq!(call(&s, "DELETE", &site, Value::Null).await.status, 200);
    assert_eq!(call(&s, "GET", &site, Value::Null).await.status, 404);
    assert_eq!(call(&s, "GET", &web, Value::Null).await.status, 404);
}
