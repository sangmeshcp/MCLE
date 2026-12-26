//! Routines: kept and listed, not run.

use crate::{invalid, not_found, BigQuery};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

pub(crate) const ROUTINE: &str = "bq_routine";
const TYPES: [&str; 4] = [
    "SCALAR_FUNCTION",
    "PROCEDURE",
    "TABLE_VALUED_FUNCTION",
    "AGGREGATE_FUNCTION",
];

fn checked(body: &Value) -> Result<(), CloudError> {
    let kind = body["routineType"].as_str().unwrap_or_default();
    if !TYPES.contains(&kind) {
        return Err(invalid(format!("Invalid routine type \"{kind}\".")));
    }
    let bodiless = body["remoteFunctionOptions"].is_object() || body["sparkOptions"].is_object();
    if !bodiless && body["definitionBody"].as_str().is_none_or(str::is_empty) {
        return Err(invalid(
            "Required parameter is missing: definitionBody".into(),
        ));
    }
    Ok(())
}

impl BigQuery {
    /// The dataset is known to exist.
    pub(crate) fn routine_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let project = input.param("projectsId").unwrap_or_default();
        let ds = input.param("datasetsId").unwrap_or_default();
        let id = input.param("routinesId").unwrap_or_default();
        let parent = format!("{project}:{ds}.");
        let key = format!("{parent}{id}");
        let what = format!("Routine {key}");
        if input.query("readMask").is_some() || input.query("filter").is_some() {
            return Err(CloudError::new(
                ErrorKind::NotImplemented,
                "MCLE: readMask and filter are not implemented for routines",
            ));
        }
        let now = self.millis();
        Ok(OpOutput::json(match op {
            "routines.insert" => {
                let id = input.body["routineReference"]["routineId"]
                    .as_str()
                    .unwrap_or_default();
                let valid = (1..=256).contains(&id.len())
                    && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if !valid {
                    return Err(invalid(format!("Invalid routine ID \"{id}\".")));
                }
                checked(&input.body)?;
                let key = format!("{parent}{id}");
                let mut body = input.body.clone();
                body["routineReference"] =
                    json!({"projectId": project, "datasetId": ds, "routineId": id});
                body["etag"] = json!(self.host.ids.hex(16));
                body["creationTime"] = json!(now);
                body["lastModifiedTime"] = json!(now);
                let target = CrudTarget {
                    id: key.clone(),
                    name: id.to_string(),
                    parent: parent.clone(),
                };
                self.engine
                    .create(sb, ROUTINE, &target, body)?
                    .ok_or_else(|| {
                        CloudError::new(
                            ErrorKind::Conflict,
                            format!("Already Exists: Routine {key}"),
                        )
                        .with_code("duplicate")
                    })?
                    .body
            }
            "routines.list" => {
                let all: Vec<Value> = self
                    .engine
                    .list(sb, ROUTINE, &parent)
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({ "routines": all })
            }
            "routines.get" => self.get(ctx, ROUTINE, &key, &what)?.body,
            "routines.update" => {
                let rec = self.get(ctx, ROUTINE, &key, &what)?;
                checked(&input.body)?;
                let mut body = input.body.clone();
                body["routineReference"] = rec.body["routineReference"].clone();
                body["creationTime"] = rec.body["creationTime"].clone();
                body["lastModifiedTime"] = json!(now);
                body["etag"] = json!(self.host.ids.hex(16));
                self.engine.replace(sb, rec, body)?.body
            }
            "routines.delete" => {
                if self.engine.delete(sb, ROUTINE, &key).is_none() {
                    return Err(not_found(&what));
                }
                return Ok(OpOutput::empty(204));
            }
            _ => return Err(CloudError::not_implemented("bigquery", op)),
        }))
    }
}
