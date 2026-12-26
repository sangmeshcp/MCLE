#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// Core subnets DB systems are placed in.
static SUBNET: Kind = Kind::new("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE");

const SHAPES: [(&str, i64, i64); 6] = [
    ("MySQL.2", 2, 16),
    ("MySQL.4", 4, 32),
    ("MySQL.8", 8, 64),
    ("MySQL.VM.Standard.E4.1.8GB", 1, 8),
    ("MySQL.VM.Standard.E4.2.16GB", 2, 16),
    ("MySQL.VM.Standard.E4.4.32GB", 4, 32),
];
const VERSIONS: [&str; 2] = ["8.0.43", "8.4.6"];

static KINDS: [Kind; 1] = [Kind::new(
    "DbSystem",
    "DbSystems",
    "dbSystemId",
    "mysqldbsystem",
    "ACTIVE",
)
.with_tombstone("DELETED")];

/// MySQL HeatWave DB systems.
pub struct Mysql {
    ocids: Ocids,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Mysql {
        ocids: Ocids::new(host),
        host: host.clone(),
    })
}

fn fill(_kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    b.remove("adminPassword");
    let shape = b
        .get("shapeName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !SHAPES.iter().any(|s| s.0 == shape) {
        return Err(ocid::invalid(format!("Shape {shape} is not valid")));
    }
    let version = b
        .get("mysqlVersion")
        .and_then(Value::as_str)
        .unwrap_or(VERSIONS[1])
        .to_string();
    b.insert("mysqlVersion".into(), json!(version));
    defaults(
        b,
        json!({
            "dataStorageSizeInGBs": 50,
            "isHighlyAvailable": false,
            "crashRecovery": "ENABLED",
            "databaseManagement": "DISABLED",
            "databaseMode": "READ_WRITE",
            "accessMode": "UNRESTRICTED",
            "port": 3306,
            "portX": 33060,
            "hostnameLabel": null,
            "configurationId": null,
            "faultDomain": "FAULT-DOMAIN-1",
            "description": null,
            "backupPolicy": {"isEnabled": true, "retentionInDays": 7, "windowStartTime": "00:00",
                "pitrPolicy": {"isEnabled": true}, "freeformTags": {}, "definedTags": {}, "copyPolicies": []},
            "maintenance": {"windowStartTime": "SUNDAY 00:00", "maintenanceScheduleType": "REGULAR", "versionPreference": "OLDEST", "versionTrackPreference": "FOLLOW"},
            "deletionPolicy": {"automaticBackupRetention": "DELETE", "finalBackup": "SKIP_FINAL_BACKUP", "isDeleteProtected": false},
            "dataStorage": {"isAutoExpandStorageEnabled": false, "dataStorageSizeInGBs": 50, "dataStorageSizeLimitInGBs": 32768, "allocatedStorageSizeInGBs": 50, "maxStorageSizeInGBs": null},
            "secureConnections": {"certificateGenerationType": "SYSTEM", "certificateId": null},
            "encryptData": {"keyGenerationType": "SYSTEM", "keyId": null},
            "readEndpoint": {"isEnabled": false, "readEndpointIpAddress": null, "readEndpointHostnameLabel": null, "excludeIps": []},
            "rest": {"configuration": "DISABLED", "port": 443},
            "customerContacts": [],
            "nsgIds": [],
            "securityAttributes": {},
            "channels": [],
            "heatWaveCluster": null,
            "isHeatWaveClusterAttached": false,
            "pointInTimeRecoveryDetails": null,
            "source": null,
            "databaseConsole": {"status": "DISABLED", "port": 8443},
        }),
    );
    Ok(())
}

impl Mysql {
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
            "CreateDbSystem" => {
                let subnet = self.ocids.get(
                    ctx,
                    &SUBNET,
                    input.body["subnetId"].as_str().unwrap_or_default(),
                )?;
                let base = subnet["cidrBlock"].as_str().unwrap_or("10.0.0.0/24");
                let net = base
                    .rsplit_once('.')
                    .map_or("10.0.0", |(n, _)| n)
                    .to_string();
                let n = self.ocids.all(ctx, &KINDS[0], None).len();
                let ip = format!("{net}.{}", 100 + n);
                let label = input.body["hostnameLabel"].clone();
                input.body["ipAddress"] = json!(ip);
                input.body["endpoints"] = json!([{
                    "hostname": label,
                    "ipAddress": ip,
                    "port": 3306,
                    "portX": 33060,
                    "modes": ["READ", "WRITE"],
                    "status": "ACTIVE",
                    "statusDetails": null,
                    "resourceType": "DBSYSTEM",
                    "resourceId": null,
                }]);
            }
            "DeleteDbSystem" => {
                let id = input.param("dbSystemId").unwrap_or_default();
                if self.ocids.get(ctx, &KINDS[0], id)?["deletionPolicy"]["isDeleteProtected"]
                    == true
                {
                    return Err(ocid::conflict("The DB system is delete protected"));
                }
            }
            "StartDbSystem" | "StopDbSystem" => {
                let id = input.param("dbSystemId").unwrap_or_default();
                let state = if op == "StartDbSystem" {
                    "ACTIVE"
                } else {
                    "INACTIVE"
                };
                self.ocids
                    .update(ctx, &KINDS[0], id, &json!({"lifecycleState": state}))?;
                return Ok(OpOutput::empty(202));
            }
            "ListShapes" => {
                let wanted = input.query("name");
                return Ok(OpOutput::json(Value::Array(
                    SHAPES
                        .iter()
                        .filter(|s| wanted.is_none_or(|n| n == s.0))
                        .map(|(name, cpu, mem)| json!({"name": name, "cpuCoreCount": cpu, "memorySizeInGBs": mem, "isSupportedFor": ["DBSYSTEM"]}))
                        .collect(),
                )));
            }
            "ListVersions" => {
                return Ok(OpOutput::json(json!([{
                    "versionFamily": "8",
                    "versions": VERSIONS.iter().map(|v| json!({"version": v, "description": v})).collect::<Vec<_>>(),
                }])))
            }
            _ => {}
        }
        self.ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("mysql", op)))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Mysql {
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
        let servers = DbServers::of(&self.host);
        let key = |id: &str| format!("{}/oci-mysql/{id}", ctx.sandbox.0);
        let mut out = self.handle(ctx, meta.name, &input)?;
        match meta.name {
            "CreateDbSystem" => {
                let Body::Json(body) = &mut out.body else {
                    return Ok(out);
                };
                let id = body["id"].as_str().unwrap_or_default().to_string();
                let spec = Spec::new(Engine::Mysql)
                    .version(body["mysqlVersion"].as_str().unwrap_or("8.0"))
                    .user(input.body["adminUsername"].as_str().unwrap_or("admin"))
                    .password(input.body["adminPassword"].as_str().unwrap_or_default());
                let ep = match servers.ensure(&key(&id), &spec).await {
                    Ok(Some(ep)) => ep,
                    Ok(None) => return Ok(out),
                    Err(e) => {
                        let _ = self.ocids.delete(ctx, &KINDS[0], &id);
                        return Err(CloudError::internal(e));
                    }
                };
                let mut endpoints = body["endpoints"].clone();
                for e in endpoints.as_array_mut().into_iter().flatten() {
                    e["ipAddress"] = json!(ep.host);
                    e["port"] = json!(ep.port);
                }
                let patch = json!({"ipAddress": ep.host, "port": ep.port, "endpoints": endpoints});
                self.ocids.update(ctx, &KINDS[0], &id, &patch)?;
                for (k, v) in patch.as_object().into_iter().flatten() {
                    body[k] = v.clone();
                }
            }
            "DeleteDbSystem" => {
                servers
                    .release(&key(input.param("dbSystemId").unwrap_or_default()))
                    .await;
            }
            _ => {}
        }
        Ok(out)
    }
}
