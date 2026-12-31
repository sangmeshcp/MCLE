#![forbid(unsafe_code)]
//! OCI Data Flow: applications and their runs, kept as records. Nothing runs.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, PoisonError};

static KINDS: [Kind; 2] = [
    Kind::new(
        "Application",
        "Applications",
        "applicationId",
        "dataflowapplication",
        "ACTIVE",
    )
    .with_tombstone("DELETED"),
    Kind::new("Run", "Runs", "runId", "dataflowrun", "ACCEPTED"),
];

/// The settings a run takes from its application unless the request gives them.
const INHERITED: [&str; 12] = [
    "arguments",
    "className",
    "configuration",
    "driverShape",
    "executorShape",
    "fileUri",
    "language",
    "logsBucketUri",
    "numExecutors",
    "parameters",
    "sparkVersion",
    "warehouseBucketUri",
];

/// Serializes changes to one record.
static WRITES: Mutex<()> = Mutex::new(());

pub struct DataFlow {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(DataFlow {
        ocids: Ocids::new(host),
    })
}

fn require(b: &Map<String, Value>, keys: &[&str]) -> Result<(), CloudError> {
    for k in keys {
        if b.get(*k).is_none_or(|v| v.is_null() || v == "") {
            return Err(ocid::invalid(format!("{k} is required")));
        }
    }
    Ok(())
}

fn check_language(b: &Map<String, Value>) -> Result<(), CloudError> {
    let languages = ["SCALA", "JAVA", "PYTHON", "SQL"];
    match b.get("language") {
        Some(v) if !languages.iter().any(|l| v == l) => Err(ocid::invalid(format!(
            "language must be one of {}",
            languages.join(", ")
        ))),
        _ => Ok(()),
    }
}

impl DataFlow {
    fn create_run(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        require(&b, &["compartmentId"])?;
        if let Some(id) = b.get("applicationId").and_then(Value::as_str) {
            let application = self.ocids.get(ctx, &KINDS[0], id)?;
            if application["lifecycleState"] == "DELETED" {
                return Err(ocid::not_found("Application", id));
            }
            let mut from = Map::new();
            for k in INHERITED.iter().chain(&["displayName"]) {
                if !application[*k].is_null() {
                    from.insert((*k).to_string(), application[*k].clone());
                }
            }
            defaults(&mut b, Value::Object(from));
        }
        require(
            &b,
            &[
                "displayName",
                "driverShape",
                "executorShape",
                "language",
                "numExecutors",
                "sparkVersion",
            ],
        )?;
        check_language(&b)?;
        defaults(
            &mut b,
            json!({
                "lifecycleDetails": "MCLE does not run Spark applications",
                "dataReadInBytes": 0,
                "dataWrittenInBytes": 0,
                "runDurationInMilliseconds": 0,
                "totalOCpu": 0,
                "timeUpdated": self.ocids.now(),
            }),
        );
        b.insert("lifecycleState".into(), json!(KINDS[1].ready));
        self.ocids.create(ctx, &KINDS[1], b).map(ocid::one)
    }

    /// Applies `change` to a record that has not been deleted.
    fn modify(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        change: impl FnOnce(&mut Value) -> Result<(), CloudError>,
    ) -> Result<Value, CloudError> {
        let _guard = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
        let record = self
            .ocids
            .record(ctx, kind, id)
            .filter(|r| r.body["lifecycleState"] != "DELETED")
            .ok_or_else(|| ocid::not_found(kind.noun, id))?;
        let mut body = record.body.clone();
        change(&mut body)?;
        body["timeUpdated"] = json!(self.ocids.now());
        self.ocids.put(ctx, record, body)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let kind = &KINDS[usize::from(op.contains("Run"))];
        let id = input.param(kind.param).unwrap_or_default();
        Ok(match op {
            "CreateRun" => self.create_run(ctx, input)?,
            "CreateApplication" => {
                let mut b = input.body.as_object().cloned().unwrap_or_default();
                require(
                    &b,
                    &[
                        "compartmentId",
                        "displayName",
                        "driverShape",
                        "executorShape",
                        "language",
                        "numExecutors",
                        "sparkVersion",
                    ],
                )?;
                check_language(&b)?;
                defaults(&mut b, json!({"timeUpdated": self.ocids.now()}));
                b.insert("lifecycleState".into(), json!(kind.ready));
                ocid::one(self.ocids.create(ctx, kind, b)?)
            }
            "UpdateApplication" | "UpdateRun" => {
                let mut patch = input.body.as_object().cloned().unwrap_or_default();
                check_language(&patch)?;
                // A run accepts only its tags.
                let tags = ["definedTags", "freeformTags"];
                patch.retain(|k, v| {
                    !v.is_null()
                        && !["id", "compartmentId", "lifecycleState", "timeCreated"]
                            .contains(&k.as_str())
                        && (op == "UpdateApplication" || tags.contains(&k.as_str()))
                });
                ocid::one(self.modify(ctx, kind, id, |r| {
                    for (k, v) in patch {
                        r[k] = v;
                    }
                    Ok(())
                })?)
            }
            "DeleteApplication" => {
                self.modify(ctx, kind, id, |r| {
                    r["lifecycleState"] = json!("DELETED");
                    Ok(())
                })?;
                OpOutput::empty(204)
            }
            "DeleteRun" => {
                self.modify(ctx, kind, id, |r| {
                    if r["lifecycleState"] != "ACCEPTED" {
                        return Err(ocid::conflict("The run is not waiting to start"));
                    }
                    r["lifecycleState"] = json!("CANCELED");
                    Ok(())
                })?;
                OpOutput::empty(204)
            }
            "ChangeApplicationCompartment" | "ChangeRunCompartment" => {
                let target = input.body["compartmentId"].as_str().unwrap_or_default();
                if target.is_empty() {
                    return Err(ocid::invalid("compartmentId is required"));
                }
                let _guard = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
                self.ocids.get(ctx, kind, id)?;
                self.ocids.change_compartment(ctx, kind, id, target)?;
                OpOutput::empty(200)
            }
            _ => self
                .ocids
                .serve(ctx, &KINDS, op, input, &|_, _| Ok(()))
                .unwrap_or_else(|| Err(CloudError::not_implemented("dataflow", op)))?,
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for DataFlow {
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
