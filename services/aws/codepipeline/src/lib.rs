#![forbid(unsafe_code)]

//! CodePipeline as a control plane: pipeline declarations, their versions and stage
//! transitions. MCLE runs no pipelines, so starting one is refused.

#[path = "../gen/mod.rs"]
pub mod gen;
mod validate;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const NO_RUNS: &str =
    "MCLE does not run pipelines: CodePipeline here only keeps their declarations";

#[derive(Serialize, Deserialize)]
struct Pipeline {
    /// Every version's declaration, oldest first.
    versions: Vec<Value>,
    created: f64,
    updated: f64,
    tags: BTreeMap<String, String>,
    /// Disabled transitions by `stage/type`.
    disabled: BTreeMap<String, Value>,
}

impl Pipeline {
    fn current(&self) -> &Value {
        self.versions.last().unwrap_or(&Value::Null)
    }
}

pub struct CodePipeline {
    host: Host,
    pipelines: Store<Pipeline>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CodePipeline {
        host: host.clone(),
        pipelines: Store::new(host.state.clone(), "codepipeline-pipelines"),
        lock: Mutex::new(()),
    })
}

fn fail(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn add_tags(tags: &mut BTreeMap<String, String>, add: &Value) -> Result<(), CloudError> {
    for t in add.as_array().into_iter().flatten() {
        let key = t["key"].as_str().unwrap_or_default();
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") {
            return Err(fail("InvalidTagsException", "Invalid tag"));
        }
        tags.insert(
            key.to_string(),
            t["value"].as_str().unwrap_or_default().to_string(),
        );
    }
    if tags.len() > 50 {
        return Err(fail("TooManyTagsException", "at most 50 tags"));
    }
    Ok(())
}

fn tag_list(tags: &BTreeMap<String, String>) -> Vec<Value> {
    tags.iter()
        .map(|(k, v)| json!({ "key": k, "value": v }))
        .collect()
}

fn next_page(body: &Value, total: usize, most: usize) -> Result<(usize, usize, Value), CloudError> {
    let from = match body["nextToken"].as_str() {
        None => 0,
        Some(t) => t
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= total)
            .ok_or_else(|| fail("InvalidNextTokenException", "Invalid nextToken"))?,
    };
    let size = body["maxResults"]
        .as_u64()
        .map_or(most, |n| (n as usize).clamp(1, most));
    let next = match from + size < total {
        true => json!((from + size).to_string()),
        false => Value::Null,
    };
    Ok((from, size, next))
}

impl CodePipeline {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn run(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let prefix = format!("{account}/{region}/");
        let arn = |name: &str| format!("arn:aws:codepipeline:{region}:{account}:{name}");
        let sandbox = &ctx.sandbox;
        let load = |name: &str| {
            self.pipelines
                .get(sandbox, &format!("{prefix}{name}"))
                .ok_or_else(|| {
                    fail(
                        "PipelineNotFoundException",
                        format!("Account '{account}' does not have a pipeline with name '{name}'"),
                    )
                })
        };
        let name_of = |member: &str| {
            body[member]
                .as_str()
                .filter(|n| validate::name_ok(n))
                .ok_or_else(|| fail("ValidationException", format!("Invalid {member}")))
        };
        let save =
            |name: &str, p: &Pipeline| self.pipelines.put(sandbox, &format!("{prefix}{name}"), p);
        Ok(match op {
            "CreatePipeline" => {
                let mut declaration = body["pipeline"].clone();
                validate::check(&mut declaration)?;
                let name = declaration["name"].as_str().unwrap_or_default().to_string();
                if load(&name).is_ok() {
                    return Err(fail(
                        "PipelineNameInUseException",
                        format!("A pipeline with the name '{name}' already exists"),
                    ));
                }
                declaration["version"] = json!(1);
                let now = self.now();
                let mut p = Pipeline {
                    versions: vec![declaration],
                    created: now,
                    updated: now,
                    tags: BTreeMap::new(),
                    disabled: BTreeMap::new(),
                };
                add_tags(&mut p.tags, &body["tags"])?;
                save(&name, &p)?;
                json!({ "pipeline": p.current(), "tags": tag_list(&p.tags) })
            }
            "UpdatePipeline" => {
                let mut declaration = body["pipeline"].clone();
                validate::check(&mut declaration)?;
                let name = declaration["name"].as_str().unwrap_or_default().to_string();
                let mut p = load(&name)?;
                declaration["version"] = json!(p.versions.len() + 1);
                p.versions.push(declaration);
                p.updated = self.now();
                save(&name, &p)?;
                json!({ "pipeline": p.current() })
            }
            "GetPipeline" => {
                let name = name_of("name")?;
                let p = load(name)?;
                let declaration = match body["version"].as_u64() {
                    None => p.current(),
                    Some(v) => (v as usize)
                        .checked_sub(1)
                        .and_then(|i| p.versions.get(i))
                        .ok_or_else(|| {
                            fail(
                                "PipelineVersionNotFoundException",
                                format!("No version {v}"),
                            )
                        })?,
                };
                json!({
                    "pipeline": declaration,
                    "metadata": {
                        "pipelineArn": arn(name),
                        "created": p.created,
                        "updated": p.updated,
                    },
                })
            }
            "DeletePipeline" => {
                let name = name_of("name")?;
                self.pipelines.delete(sandbox, &format!("{prefix}{name}"));
                json!({})
            }
            "ListPipelines" => {
                let all = self.pipelines.list(sandbox, &prefix);
                let (from, size, next) = next_page(body, all.len(), 1000)?;
                let items: Vec<Value> = all
                    .iter()
                    .skip(from)
                    .take(size)
                    .map(|(_, p)| {
                        let d = p.current();
                        json!({
                            "name": d["name"],
                            "version": d["version"],
                            "pipelineType": d["pipelineType"],
                            "executionMode": d["executionMode"],
                            "created": p.created,
                            "updated": p.updated,
                        })
                    })
                    .collect();
                let mut out = json!({ "pipelines": items });
                if !next.is_null() {
                    out["nextToken"] = next;
                }
                out
            }
            "GetPipelineState" => {
                let name = name_of("name")?;
                let p = load(name)?;
                let d = p.current();
                let stages: Vec<Value> = d["stages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|s| {
                        let stage = s["name"].as_str().unwrap_or_default();
                        let transition = p
                            .disabled
                            .get(&format!("{stage}/Inbound"))
                            .cloned()
                            .unwrap_or_else(|| json!({ "enabled": true }));
                        let actions: Vec<Value> = s["actions"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|a| json!({ "actionName": a["name"] }))
                            .collect();
                        json!({
                            "stageName": stage,
                            "inboundTransitionState": transition,
                            "actionStates": actions,
                        })
                    })
                    .collect();
                json!({
                    "pipelineName": name,
                    "pipelineVersion": d["version"],
                    "stageStates": stages,
                    "created": p.created,
                    "updated": p.updated,
                })
            }
            "DisableStageTransition" | "EnableStageTransition" => {
                let name = name_of("pipelineName")?;
                let mut p = load(name)?;
                let stage = name_of("stageName")?;
                let exists = p.current()["stages"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|s| s["name"] == stage));
                if !exists {
                    return Err(fail("StageNotFoundException", format!("No stage {stage}")));
                }
                let kind = body["transitionType"]
                    .as_str()
                    .filter(|t| ["Inbound", "Outbound"].contains(t))
                    .ok_or_else(|| fail("ValidationException", "Invalid transitionType"))?;
                let key = format!("{stage}/{kind}");
                if op == "EnableStageTransition" {
                    p.disabled.remove(&key);
                } else {
                    let reason = body["reason"]
                        .as_str()
                        .filter(|r| !r.is_empty() && r.len() <= 300)
                        .ok_or_else(|| fail("ValidationException", "reason is required"))?;
                    let by = ctx.principal.id.as_str();
                    p.disabled.insert(
                        key,
                        json!({
                            "enabled": false,
                            "disabledReason": reason,
                            "lastChangedAt": self.now(),
                            "lastChangedBy": by,
                        }),
                    );
                }
                save(name, &p)?;
                json!({})
            }
            "ListPipelineExecutions" => {
                load(name_of("pipelineName")?)?;
                json!({ "pipelineExecutionSummaries": [] })
            }
            "ListActionExecutions" => {
                load(name_of("pipelineName")?)?;
                json!({ "actionExecutionDetails": [] })
            }
            "GetPipelineExecution" => {
                load(name_of("pipelineName")?)?;
                return Err(fail(
                    "PipelineExecutionNotFoundException",
                    "the pipeline has no executions",
                ));
            }
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                let given = body["resourceArn"].as_str().unwrap_or_default();
                // A client that never learned its account leaves it out of the ARN.
                let given =
                    given.replacen(&format!(":{region}::"), &format!(":{region}:{account}:"), 1);
                let name = given
                    .strip_prefix(&arn(""))
                    .ok_or_else(|| fail("InvalidArnException", format!("Invalid ARN: {given}")))?;
                let mut p = load(name).map_err(|_| {
                    fail("ResourceNotFoundException", format!("No resource {given}"))
                })?;
                match op {
                    "ListTagsForResource" => return Ok(json!({ "tags": tag_list(&p.tags) })),
                    "TagResource" => add_tags(&mut p.tags, &body["tags"])?,
                    _ => {
                        for k in body["tagKeys"].as_array().into_iter().flatten() {
                            p.tags.remove(k.as_str().unwrap_or_default());
                        }
                    }
                }
                save(name, &p)?;
                json!({})
            }
            "StartPipelineExecution" => {
                load(name_of("name")?)?;
                return Err(fail("ValidationException", NO_RUNS));
            }
            "RetryStageExecution" | "RollbackStage" | "OverrideStageCondition" => {
                return Err(fail("ValidationException", NO_RUNS));
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CodePipeline {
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
        let body: Value = match input.body {
            Value::Null => Value::Object(Map::new()),
            v => v,
        };
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.run(ctx, meta.name, &body).map(OpOutput::json)
    }
}
