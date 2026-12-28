#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// An empty zip archive, the wallet MCLE hands out.
const EMPTY_ZIP: [u8; 22] = [
    0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

static KINDS: [Kind; 2] = [
    Kind::new(
        "AutonomousDatabase",
        "AutonomousDatabases",
        "autonomousDatabaseId",
        "autonomousdatabase",
        "AVAILABLE",
    )
    .with_tombstone("TERMINATED"),
    Kind::new(
        "AutonomousDatabaseBackup",
        "AutonomousDatabaseBackups",
        "autonomousDatabaseBackupId",
        "autonomousdatabasebackup",
        "ACTIVE",
    ),
];

/// Database: Autonomous Databases, as records. No database engine runs behind them.
pub struct Database {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Database {
        ocids: Ocids::new(host),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    if kind.noun != "AutonomousDatabase" {
        return Ok(());
    }
    b.remove("adminPassword");
    let workload = b
        .get("dbWorkload")
        .and_then(Value::as_str)
        .unwrap_or("OLTP")
        .to_string();
    let compute = b
        .get("computeCount")
        .and_then(Value::as_f64)
        .or_else(|| {
            b.get("cpuCoreCount")
                .and_then(Value::as_f64)
                .map(|c| c * 2.0)
        })
        .unwrap_or(2.0);
    let tbs = b
        .get("dataStorageSizeInTBs")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    defaults(
        b,
        json!({
            "dbWorkload": workload,
            "dbVersion": "19c",
            "computeModel": "ECPU",
            "computeCount": compute,
            "cpuCoreCount": null,
            "dataStorageSizeInTBs": tbs,
            "dataStorageSizeInGBs": tbs * 1024,
            "isFreeTier": false,
            "isDedicated": false,
            "isAutoScalingEnabled": false,
            "isAutoScalingForStorageEnabled": false,
            "isMtlsConnectionRequired": true,
            "isPreviewVersionWithServiceTermsAccepted": false,
            "licenseModel": "LICENSE_INCLUDED",
            "isAccessControlEnabled": false,
            "whitelistedIps": [],
            "nsgIds": [],
            "isDataGuardEnabled": false,
            "isLocalDataGuardEnabled": false,
            "permissionLevel": "UNRESTRICTED",
            "openMode": "READ_WRITE",
            "characterSet": "AL32UTF8",
            "ncharacterSet": "AL16UTF16",
            "backupRetentionPeriodInDays": 60,
            "customerContacts": [],
            "subnetId": null,
            "privateEndpoint": null,
            "privateEndpointLabel": null,
            "privateEndpointIp": null,
        }),
    );
    Ok(())
}

impl Database {
    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return out;
        }
        let mut input = input.clone();
        match op {
            "CreateAutonomousDatabase" => {
                let name = input.body["dbName"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if name.is_empty()
                    || name.len() > 30
                    || !name.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    return Err(ocid::invalid("dbName must be 1-30 letters and digits"));
                }
                self.ocids.refuse_duplicate(
                    ctx,
                    &KINDS[0],
                    &input.body,
                    "dbName",
                    "compartmentId",
                )?;
                let id = self.ocids.new_ocid(ctx, KINDS[0].ocid);
                let region = Ocids::region(ctx);
                let host = format!("adb.{region}.oraclecloud.com");
                let lower = name.to_ascii_lowercase();
                let slug = id[id.len() - 12..].to_string();
                let profile = |level: &str| {
                    format!("(description=(address=(protocol=tcps)(port=1522)(host={host}))(connect_data=(service_name={slug}_{lower}_{level}.adb.oraclecloud.com)))")
                };
                input.body["id"] = json!(id);
                input.body["serviceConsoleUrl"] = json!(format!(
                    "https://{host}/console/index.html?tenant_name=MCLE&database_name={name}"
                ));
                input.body["connectionStrings"] = json!({
                    "high": profile("high"),
                    "medium": profile("medium"),
                    "low": profile("low"),
                    "dedicated": null,
                    "allConnectionStrings": {"HIGH": profile("high"), "MEDIUM": profile("medium"), "LOW": profile("low")},
                    "profiles": [],
                });
                input.body["connectionUrls"] = json!({
                    "apexUrl": format!("https://{slug}-{lower}.adb.{region}.oraclecloudapps.com/ords/apex"),
                    "sqlDevWebUrl": format!("https://{slug}-{lower}.adb.{region}.oraclecloudapps.com/ords/sql-developer"),
                    "machineLearningUserManagementUrl": null,
                    "graphStudioUrl": null,
                    "mongoDbUrl": null,
                    "ordsUrl": format!("https://{slug}-{lower}.adb.{region}.oraclecloudapps.com/ords/"),
                    "databaseTransformsUrl": null,
                    "machineLearningNotebookUrl": null,
                });
            }
            "StartAutonomousDatabase" | "StopAutonomousDatabase" => {
                let id = input.param("autonomousDatabaseId").unwrap_or_default();
                let state = if op == "StartAutonomousDatabase" {
                    "AVAILABLE"
                } else {
                    "STOPPED"
                };
                return self
                    .ocids
                    .update(ctx, &KINDS[0], id, &json!({"lifecycleState": state}))
                    .map(ocid::one);
            }
            "GenerateAutonomousDatabaseWallet" => {
                let id = input.param("autonomousDatabaseId").unwrap_or_default();
                self.ocids.get(ctx, &KINDS[0], id)?;
                return Ok(OpOutput {
                    status: 200,
                    headers: Vec::new(),
                    body: mcle_sdk::Body::Bytes {
                        content_type: "application/octet-stream".into(),
                        data: EMPTY_ZIP.to_vec().into(),
                    },
                });
            }
            "RestartAutonomousDatabase" => {
                let id = input.param("autonomousDatabaseId").unwrap_or_default();
                let db = self.ocids.get(ctx, &KINDS[0], id)?;
                if db["lifecycleState"] != "AVAILABLE" {
                    return Err(ocid::conflict("Only an available database can restart"));
                }
                return Ok(ocid::one(db));
            }
            "GetAutonomousDatabaseWallet" | "UpdateAutonomousDatabaseWallet" => {
                let id = input.param("autonomousDatabaseId").unwrap_or_default();
                let db = self.ocids.get(ctx, &KINDS[0], id)?;
                if op.starts_with("Update") {
                    if input.body["shouldRotate"] == true {
                        let patch = json!({"walletTimeRotated": self.ocids.now()});
                        self.ocids.update(ctx, &KINDS[0], id, &patch)?;
                    }
                    return Ok(OpOutput::empty(202));
                }
                return Ok(OpOutput::json(json!({
                    "lifecycleState": "ACTIVE",
                    "timeRotated": db["walletTimeRotated"],
                })));
            }
            "ListAutonomousDbVersions" => {
                let list: Vec<Value> = ["19c", "23ai"]
                    .iter()
                    .map(|v| json!({"version": v, "isDedicated": false, "isPaidEnabled": true}))
                    .collect();
                return Ok(OpOutput::json(json!(list)));
            }
            "ListAutonomousDatabaseCharacterSets" => {
                return Ok(OpOutput::json(json!([
                    {"name": "AL32UTF8"}, {"name": "WE8ISO8859P1"}
                ])));
            }
            "CreateAutonomousDatabaseBackup" => {
                let db = input.body["autonomousDatabaseId"]
                    .as_str()
                    .unwrap_or_default();
                let db = self.ocids.get(ctx, &KINDS[0], db)?;
                input.body["compartmentId"] = db["compartmentId"].clone();
                input.body["dbVersion"] = db["dbVersion"].clone();
                input.body["type"] = json!("FULL");
                input.body["isAutomatic"] = json!(false);
                input.body["isRestorable"] = json!(false);
                input.body["timeStarted"] = json!(self.ocids.now());
                input.body["timeEnded"] = json!(self.ocids.now());
            }
            "ListAutonomousDatabaseBackups" => {
                let list: Vec<Value> = self
                    .ocids
                    .all(ctx, &KINDS[1], input.query("compartmentId"))
                    .into_iter()
                    .filter(|b| {
                        input
                            .query("autonomousDatabaseId")
                            .is_none_or(|d| b["autonomousDatabaseId"] == d)
                    })
                    .collect();
                return Ok(OpOutput::json(json!(list)));
            }
            _ => {}
        }
        self.ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("database", op)))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Database {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.handle(ctx, meta.name, &input)
    }
}
