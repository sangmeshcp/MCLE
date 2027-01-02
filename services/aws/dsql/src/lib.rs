#![forbid(unsafe_code)]
//! Aurora DSQL: clusters, their policies and tags, as records. There is no database.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const MAX_TAGS: usize = 50;

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Dsql {
        host: host.clone(),
        clusters: Store::new(host.state.clone(), "dsql"),
        lock: Mutex::new(()),
    })
}

struct Dsql {
    host: Host,
    /// Keys are `{account}/{region}/{identifier}`.
    clusters: Store<Value>,
    lock: Mutex<()>,
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message.into()).with_code("ConflictException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

struct Place {
    sb: SandboxId,
    account: String,
    region: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    fn key(&self, id: &str) -> String {
        format!("{}/{}/{id}", self.account, self.region)
    }

    fn arn(&self, id: &str) -> String {
        format!("arn:aws:dsql:{}:{}:cluster/{id}", self.region, self.account)
    }
}

/// `AWS_OWNED_KMS_KEY`, or a key ARN.
fn encryption(given: Option<&str>) -> Result<Value, CloudError> {
    Ok(match given {
        None | Some("AWS_OWNED_KMS_KEY") => {
            json!({"encryptionType": "AWS_OWNED_KMS_KEY", "encryptionStatus": "ENABLED"})
        }
        Some(arn) if arn.starts_with("arn:aws:kms:") => json!({
            "encryptionType": "CUSTOMER_MANAGED_KMS_KEY",
            "kmsKeyArn": arn,
            "encryptionStatus": "ENABLED",
        }),
        Some(_) => {
            return Err(invalid(
                "kmsEncryptionKey must be AWS_OWNED_KMS_KEY or a key ARN",
            ))
        }
    })
}

fn policy_document(text: &str) -> Result<(), CloudError> {
    serde_json::from_str::<Map<String, Value>>(text)
        .ok()
        .filter(|d| d.contains_key("Statement"))
        .map(|_| ())
        .ok_or_else(|| invalid("The policy is not a policy document"))
}

fn check_tags(tags: &Map<String, Value>) -> Result<(), CloudError> {
    if tags.len() > MAX_TAGS {
        return Err(CloudError::invalid("A cluster takes up to 50 tags")
            .with_code("ServiceQuotaExceededException"));
    }
    if tags
        .iter()
        .any(|(k, v)| k.is_empty() || k.len() > 128 || v.as_str().is_none_or(|v| v.len() > 256))
    {
        return Err(invalid("A tag key or value is not valid"));
    }
    Ok(())
}

fn summary(record: &Value) -> Value {
    json!({
        "identifier": record["identifier"],
        "arn": record["arn"],
        "status": record["status"],
        "creationTime": record["creationTime"],
    })
}

impl Dsql {
    fn load(&self, p: &Place, id: &str) -> Result<Value, CloudError> {
        self.clusters
            .get(&p.sb, &p.key(id))
            .ok_or_else(|| missing(format!("Cluster {id} not found")))
    }

    fn save(&self, p: &Place, record: &Value) -> Result<(), CloudError> {
        let id = record["identifier"].as_str().unwrap_or_default();
        self.clusters.put(&p.sb, &p.key(id), record)
    }

    fn create(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        if !b["multiRegionProperties"].is_null() {
            return Err(invalid("MCLE does not support multi-Region clusters"));
        }
        let token = b["clientToken"].as_str();
        if let Some(token) = token {
            let prefix = p.key("");
            if let Some((_, made)) = self
                .clusters
                .list(&p.sb, &prefix)
                .into_iter()
                .find(|(_, c)| c["_token"] == token)
            {
                return Ok(made);
            }
        }
        let tags = b["tags"].as_object().cloned().unwrap_or_default();
        check_tags(&tags)?;
        let id = self
            .host
            .ids
            .pick_alphabet(26, b"abcdefghijklmnopqrstuvwxyz0123456789");
        let mut record = json!({
            "identifier": id,
            "arn": p.arn(&id),
            "status": "ACTIVE",
            "creationTime": self.host.clock.now().unix_timestamp(),
            "deletionProtectionEnabled": b["deletionProtectionEnabled"] != false,
            "encryptionDetails": encryption(b["kmsEncryptionKey"].as_str())?,
            "tags": tags,
        });
        if let Some(policy) = b["policy"].as_str() {
            policy_document(policy)?;
            record["_policy"] = json!({"policy": policy, "policyVersion": "1"});
        }
        if !b["metricGroups"].is_null() {
            record["metricGroups"] = b["metricGroups"].clone();
        }
        if let Some(token) = token {
            record["_token"] = json!(token);
        }
        self.save(p, &record)?;
        Ok(record)
    }

    /// The policy version a change must name, when it names one.
    fn expected(record: &Value, given: Option<&str>) -> Result<u64, CloudError> {
        let current = record["_policy"]["policyVersion"].as_str();
        if given.is_some_and(|g| Some(g) != current) {
            return Err(conflict("The policy version has changed"));
        }
        Ok(record["_versions"]
            .as_u64()
            .or_else(|| current.and_then(|v| v.parse().ok()))
            .unwrap_or(0))
    }

    fn tagged(&self, p: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let arn = input.param("resourceArn").unwrap_or_default();
        let arn = mcle_sdk::util::percent_decode(arn);
        let id = arn
            .strip_prefix(&p.arn(""))
            .ok_or_else(|| missing(format!("{arn} not found")))?;
        self.load(p, id)
    }

    fn call(&self, p: &Place, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let b = &input.body;
        let id = input.param("identifier").unwrap_or_default();
        Ok(match op {
            "CreateCluster" => {
                let record = self.create(p, b)?;
                let mut out = summary(&record);
                for m in [
                    "deletionProtectionEnabled",
                    "encryptionDetails",
                    "metricGroups",
                ] {
                    if !record[m].is_null() {
                        out[m] = record[m].clone();
                    }
                }
                out
            }
            "GetCluster" => {
                let mut record = self.load(p, id)?;
                if let Some(m) = record.as_object_mut() {
                    m.retain(|k, _| !k.starts_with('_'));
                }
                record
            }
            "ListClusters" => {
                let size = match input.query("max-results") {
                    None => 100,
                    Some(n) => n
                        .parse()
                        .ok()
                        .filter(|n| (1..=100).contains(n))
                        .ok_or_else(|| invalid("maxResults must be from 1 to 100"))?,
                };
                let start: usize = match input.query("next-token") {
                    None => 0,
                    Some(t) => t.parse().map_err(|_| invalid("Invalid nextToken"))?,
                };
                let all = self.clusters.list(&p.sb, &p.key(""));
                let total = all.len();
                let found: Vec<Value> = all
                    .into_iter()
                    .skip(start)
                    .take(size)
                    .map(|(_, c)| json!({"identifier": c["identifier"], "arn": c["arn"]}))
                    .collect();
                let end = start + found.len();
                let mut out = json!({ "clusters": found });
                if end < total {
                    out["nextToken"] = json!(end.to_string());
                }
                out
            }
            "UpdateCluster" => {
                let mut record = self.load(p, id)?;
                if !b["multiRegionProperties"].is_null() {
                    return Err(invalid("MCLE does not support multi-Region clusters"));
                }
                if let Some(protect) = b["deletionProtectionEnabled"].as_bool() {
                    record["deletionProtectionEnabled"] = json!(protect);
                }
                if let Some(key) = b["kmsEncryptionKey"].as_str() {
                    record["encryptionDetails"] = encryption(Some(key))?;
                }
                if !b["metricGroups"].is_null() {
                    record["metricGroups"] = b["metricGroups"].clone();
                }
                self.save(p, &record)?;
                summary(&record)
            }
            "DeleteCluster" => {
                let record = self.load(p, id)?;
                if record["deletionProtectionEnabled"] == true {
                    return Err(conflict("The cluster has deletion protection enabled"));
                }
                self.clusters.delete(&p.sb, &p.key(id));
                let mut out = summary(&record);
                out["status"] = json!("DELETING");
                out
            }
            "GetVpcEndpointServiceName" => {
                self.load(p, id)?;
                let suffix: String = id.chars().take(4).collect();
                json!({"serviceName": format!("com.amazonaws.{}.dsql-{suffix}", p.region)})
            }
            "PutClusterPolicy" => {
                let mut record = self.load(p, id)?;
                let policy = b["policy"]
                    .as_str()
                    .ok_or_else(|| invalid("policy is required"))?;
                policy_document(policy)?;
                let last = Self::expected(&record, b["expectedPolicyVersion"].as_str())?;
                let version = (last + 1).to_string();
                record["_versions"] = json!(last + 1);
                record["_policy"] = json!({"policy": policy, "policyVersion": version});
                self.save(p, &record)?;
                json!({ "policyVersion": version })
            }
            "GetClusterPolicy" => {
                let record = self.load(p, id)?;
                match &record["_policy"] {
                    Value::Null => return Err(missing("The cluster has no policy")),
                    policy => policy.clone(),
                }
            }
            "DeleteClusterPolicy" => {
                let mut record = self.load(p, id)?;
                let version = record["_policy"]["policyVersion"].clone();
                if version.is_null() {
                    return Err(missing("The cluster has no policy"));
                }
                let last = Self::expected(&record, input.query("expected-policy-version"))?;
                record["_versions"] = json!(last);
                record["_policy"] = Value::Null;
                self.save(p, &record)?;
                json!({ "policyVersion": version })
            }
            "ListTagsForResource" => json!({ "tags": self.tagged(p, input)?["tags"] }),
            "TagResource" | "UntagResource" => {
                let mut record = self.tagged(p, input)?;
                let mut tags = record["tags"].as_object().cloned().unwrap_or_default();
                if op == "TagResource" {
                    tags.extend(b["tags"].as_object().cloned().unwrap_or_default());
                    check_tags(&tags)?;
                } else {
                    for (k, v) in &input.query {
                        if k == "tagKeys" {
                            tags.remove(v);
                        }
                    }
                }
                record["tags"] = Value::Object(tags);
                self.save(p, &record)?;
                json!({})
            }
            other => return Err(CloudError::not_implemented("dsql", other)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Dsql {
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
        self.call(&Place::of(ctx), meta.name, &input)
            .map(OpOutput::json)
    }
}
