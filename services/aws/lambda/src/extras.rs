//! Provisioned concurrency, code signing configurations, layer version permissions and
//! resource policies.

use crate::{conflict, invalid, not_found, now_iso, parse_name, scope, Lambda};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::util::percent_decode;
use mcle_sdk::{CloudError, CrudRecord, OpInput, OpOutput, RequestContext, Store};
use serde_json::{json, Map, Value};

/// What the account may reserve or provision, leaving the unreserved minimum of 100.
const ASSIGNABLE: u64 = 900;

fn missing_provisioned() -> CloudError {
    not_found("No Provisioned Concurrency Config found for this function".into())
        .with_code("ProvisionedConcurrencyConfigNotFoundException")
}

fn stale_revision() -> CloudError {
    CloudError::new(
        ErrorKind::Conflict,
        "The Revision Id provided does not match the latest Revision Id.",
    )
    .with_code("PreconditionFailedException")
    .with_status(412)
}

/// One page of `items` by `Marker` (an offset) and `MaxItems`.
fn page(input: &OpInput, items: Vec<Value>, field: &str, max: usize) -> Value {
    let from: usize = input
        .query("Marker")
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    let max = input
        .query("MaxItems")
        .and_then(|m| m.parse().ok())
        .filter(|m| *m >= 1)
        .unwrap_or(max)
        .min(max);
    let total = items.len();
    let shown: Vec<Value> = items.into_iter().skip(from).take(max).collect();
    let next = from + shown.len();
    let mut out = json!({ field: shown });
    if next < total {
        out["NextMarker"] = json!(next.to_string());
    }
    out
}

fn provisioned_view(config: &Value) -> Value {
    let n = &config["n"];
    json!({
        "RequestedProvisionedConcurrentExecutions": n,
        "AllocatedProvisionedConcurrentExecutions": n,
        "AvailableProvisionedConcurrentExecutions": n,
        "Status": "READY",
        "LastModified": config["LastModified"],
    })
}

/// The provisioned executions of every qualifier of a function but `except`.
pub(crate) fn provisioned_total(body: &Value, except: &str) -> u64 {
    body["_Provisioned"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(q, _)| q.as_str() != except)
        .filter_map(|(_, c)| c["n"].as_u64())
        .sum()
}

impl Lambda {
    fn signing_configs(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "lambda-code-signing-configs")
    }

    fn signing_config(&self, ctx: &RequestContext, arn: &str) -> Result<Value, CloudError> {
        self.signing_configs()
            .get(&ctx.sandbox, arn)
            .ok_or_else(|| {
                not_found(format!(
                    "The code signing configuration {arn} does not exist"
                ))
            })
    }

    /// Checks a deployment against the function's code signing configuration. MCLE has no
    /// signer, so all code is unsigned: an enforcing configuration refuses it.
    pub(crate) fn check_signing(
        &self,
        ctx: &RequestContext,
        config: &str,
        image: bool,
    ) -> Result<(), CloudError> {
        if config.is_empty() {
            return Ok(());
        }
        let found = self
            .signing_config(ctx, config)
            .map_err(|e| e.with_code("CodeSigningConfigNotFoundException"))?;
        if image {
            return Err(invalid(
                "Code signing is not supported for functions created with container images",
            ));
        }
        if found["CodeSigningPolicies"]["UntrustedArtifactOnDeployment"] == "Enforce" {
            return Err(CloudError::invalid(
                "The code signature failed one or more of the integrity checks",
            )
            .with_code("CodeVerificationFailedException"));
        }
        Ok(())
    }

    pub(crate) fn signing_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let arn = percent_decode(input.param("CodeSigningConfigArn").unwrap_or_default());
        let store = self.signing_configs();
        let public = |c: &Value| {
            let mut c = c.clone();
            if let Some(o) = c.as_object_mut() {
                o.remove("_Tags");
            }
            c
        };
        let check = |b: &Value| -> Result<(), CloudError> {
            if let Some(p) = b.get("AllowedPublishers") {
                let profiles = p["SigningProfileVersionArns"].as_array();
                if profiles.is_none_or(|a| a.is_empty() || a.len() > 20) {
                    return Err(invalid(
                        "AllowedPublishers needs 1 to 20 SigningProfileVersionArns",
                    ));
                }
            }
            let policy = &b["CodeSigningPolicies"]["UntrustedArtifactOnDeployment"];
            if !policy.is_null() && policy != "Warn" && policy != "Enforce" {
                return Err(invalid(
                    "UntrustedArtifactOnDeployment must be Warn or Enforce",
                ));
            }
            Ok(())
        };
        let functions = || -> Vec<CrudRecord> {
            let (account, region) = scope(ctx);
            let prefix = format!("{account}/{region}/");
            self.generic
                .engine()
                .list(&ctx.sandbox, "function", "")
                .into_iter()
                .filter(|r| r.id.starts_with(&prefix))
                .collect()
        };
        Ok(match op {
            "CreateCodeSigningConfig" => {
                if b.get("AllowedPublishers").is_none() {
                    return Err(invalid("AllowedPublishers is required"));
                }
                check(b)?;
                let (account, region) = scope(ctx);
                let id = format!("csc-{}", &self.host.ids.uuid().simple().to_string()[..17]);
                let arn = format!("arn:aws:lambda:{region}:{account}:code-signing-config:{id}");
                let mut config = json!({
                    "CodeSigningConfigId": id,
                    "CodeSigningConfigArn": arn,
                    "Description": b["Description"].as_str().unwrap_or_default(),
                    "AllowedPublishers": b["AllowedPublishers"],
                    "CodeSigningPolicies": {"UntrustedArtifactOnDeployment": "Warn"},
                    "LastModified": now_iso(&self.host),
                    "_Tags": b["Tags"].as_object().cloned().unwrap_or_default(),
                });
                if let Some(p) = b.get("CodeSigningPolicies") {
                    config["CodeSigningPolicies"] = p.clone();
                }
                store.put(&ctx.sandbox, &arn, &config)?;
                OpOutput::json_status(201, json!({"CodeSigningConfig": public(&config)}))
            }
            "GetCodeSigningConfig" => OpOutput::json(
                json!({"CodeSigningConfig": public(&self.signing_config(ctx, &arn)?)}),
            ),
            "UpdateCodeSigningConfig" => {
                let mut config = self.signing_config(ctx, &arn)?;
                check(b)?;
                for k in ["Description", "AllowedPublishers", "CodeSigningPolicies"] {
                    if let Some(v) = b.get(k) {
                        config[k] = v.clone();
                    }
                }
                config["LastModified"] = json!(now_iso(&self.host));
                store.put(&ctx.sandbox, &arn, &config)?;
                OpOutput::json(json!({"CodeSigningConfig": public(&config)}))
            }
            "DeleteCodeSigningConfig" => {
                self.signing_config(ctx, &arn)?;
                if functions()
                    .iter()
                    .any(|r| r.body["_CodeSigningConfig"]["CodeSigningConfigArn"] == arn.as_str())
                {
                    return Err(conflict(
                        "The code signing configuration is still used by a function",
                    ));
                }
                store.delete(&ctx.sandbox, &arn);
                OpOutput::empty(204)
            }
            "ListCodeSigningConfigs" => {
                let (account, region) = scope(ctx);
                let prefix = format!("arn:aws:lambda:{region}:{account}:");
                let mut all = store.list(&ctx.sandbox, &prefix);
                all.sort_by(|a, b| a.0.cmp(&b.0));
                let all = all.iter().map(|(_, c)| public(c)).collect();
                OpOutput::json(page(input, all, "CodeSigningConfigs", 10000))
            }
            "ListFunctionsByCodeSigningConfig" => {
                self.signing_config(ctx, &arn)?;
                let used = functions()
                    .into_iter()
                    .filter(|r| {
                        r.body["_CodeSigningConfig"]["CodeSigningConfigArn"] == arn.as_str()
                    })
                    .map(|r| r.body["FunctionArn"].clone())
                    .collect();
                OpOutput::json(page(input, used, "FunctionArns", 10000))
            }
            "PutFunctionCodeSigningConfig" => {
                let (rec, _) = self.target(ctx, input)?;
                let config = b["CodeSigningConfigArn"].as_str().unwrap_or_default();
                self.signing_config(ctx, config)
                    .map_err(|e| e.with_code("CodeSigningConfigNotFoundException"))?;
                if rec.body["PackageType"] == "Image" {
                    return Err(invalid(
                        "Code signing is not supported for functions created with container images",
                    ));
                }
                let name = rec.body["FunctionName"].clone();
                let mut body = rec.body.clone();
                body["_CodeSigningConfig"] = json!({"CodeSigningConfigArn": config});
                self.save(ctx, rec, body)?;
                OpOutput::json(json!({"CodeSigningConfigArn": config, "FunctionName": name}))
            }
            "GetFunctionCodeSigningConfig" => {
                let (rec, _) = self.target(ctx, input)?;
                let config = rec.body["_CodeSigningConfig"]["CodeSigningConfigArn"]
                    .as_str()
                    .unwrap_or_default();
                OpOutput::json(json!({
                    "CodeSigningConfigArn": config,
                    "FunctionName": rec.body["FunctionName"],
                }))
            }
            "DeleteFunctionCodeSigningConfig" => {
                let (rec, _) = self.target(ctx, input)?;
                let mut body = rec.body.clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("_CodeSigningConfig");
                }
                self.save(ctx, rec, body)?;
                OpOutput::empty(204)
            }
            _ => return Err(CloudError::not_implemented("lambda", op)),
        })
    }

    /// `TagResource`, `UntagResource` and `ListTags` on a code signing configuration.
    pub(crate) fn signing_tags(
        &self,
        ctx: &RequestContext,
        op: &str,
        arn: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut config = self.signing_config(ctx, arn)?;
        let mut tags: Map<String, Value> = config["_Tags"].as_object().cloned().unwrap_or_default();
        match op {
            "ListTags" => return Ok(OpOutput::json(json!({ "Tags": tags }))),
            "TagResource" => {
                tags.extend(input.body["Tags"].as_object().cloned().unwrap_or_default());
            }
            _ => {
                for (k, v) in &input.query {
                    if k == "tagKeys" {
                        tags.remove(v);
                    }
                }
            }
        }
        config["_Tags"] = Value::Object(tags);
        self.signing_configs().put(&ctx.sandbox, arn, &config)?;
        Ok(OpOutput::empty(204))
    }

    pub(crate) fn provisioned_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (rec, q) = self.target(ctx, input)?;
        let arn = rec.body["FunctionArn"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let mut configs = rec.body["_Provisioned"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if op == "ListProvisionedConcurrencyConfigs" {
            let all = configs
                .iter()
                .map(|(q, c)| {
                    let mut v = provisioned_view(c);
                    v["FunctionArn"] = json!(format!("{arn}:{q}"));
                    v
                })
                .collect();
            return Ok(OpOutput::json(page(
                input,
                all,
                "ProvisionedConcurrencyConfigs",
                50,
            )));
        }
        let q = q.ok_or_else(|| invalid("A qualifier is required"))?;
        if q == "$LATEST" {
            return Err(invalid(
                "Provisioned Concurrency Configs cannot be applied to unpublished function versions",
            ));
        }
        // The version a qualifier stands for, which must exist.
        let version = match rec.body["_aliases"].get(&q) {
            Some(a) => a["FunctionVersion"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            None => self.resolve(&rec, Some(&q))?.1,
        };
        Ok(match op {
            "PutProvisionedConcurrencyConfig" => {
                if version == "$LATEST" {
                    return Err(invalid(
                        "Provisioned Concurrency Configs cannot be applied to an alias of $LATEST",
                    ));
                }
                let n = input.body["ProvisionedConcurrentExecutions"]
                    .as_u64()
                    .filter(|n| *n >= 1)
                    .ok_or_else(|| invalid("ProvisionedConcurrentExecutions must be at least 1"))?;
                let twin = configs.keys().any(|other| {
                    let of = rec.body["_aliases"]
                        .get(other)
                        .and_then(|a| a["FunctionVersion"].as_str())
                        .unwrap_or(other);
                    *other != q && of == version
                });
                if twin {
                    return Err(conflict(
                        "There is already a Provisioned Concurrency Config for this version",
                    ));
                }
                let mut body = rec.body.clone();
                let total = provisioned_total(&body, &q) + n;
                let reserved = body["_Concurrency"]["ReservedConcurrentExecutions"].as_u64();
                if total > reserved.unwrap_or(ASSIGNABLE) {
                    return Err(invalid(
                        "Provisioned concurrency exceeds the function's reserved concurrency or the account's unreserved concurrency",
                    ));
                }
                let config = json!({"n": n, "LastModified": now_iso(&self.host)});
                configs.insert(q, config.clone());
                body["_Provisioned"] = Value::Object(configs);
                self.save(ctx, rec, body)?;
                OpOutput::json_status(202, provisioned_view(&config))
            }
            "GetProvisionedConcurrencyConfig" => OpOutput::json(provisioned_view(
                configs.get(&q).ok_or_else(missing_provisioned)?,
            )),
            _ => {
                configs.remove(&q);
                let mut body = rec.body.clone();
                body["_Provisioned"] = Value::Object(configs);
                self.save(ctx, rec, body)?;
                OpOutput::empty(204)
            }
        })
    }

    /// `PutResourcePolicy` and its siblings, on a function, version or alias. The statements
    /// are those `AddPermission` keeps.
    pub(crate) fn resource_policy_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let resource = percent_decode(input.param("ResourceArn").unwrap_or_default());
        if !resource.contains(":function:") {
            return Err(invalid("MCLE keeps resource policies on functions only"));
        }
        let (name, q) = parse_name(&resource);
        let rec = self.record(ctx, &name)?;
        if let Some(q) = &q {
            self.resolve(&rec, Some(q))?;
        }
        let function = rec.body["FunctionArn"].as_str().unwrap_or_default();
        let arn = match q.as_deref() {
            Some(q) if q != "$LATEST" => format!("{function}:{q}"),
            _ => function.to_string(),
        };
        let mut statements = rec.body["_policy"].as_array().cloned().unwrap_or_default();
        let mine = |s: &Value| s["Resource"] == arn.as_str();
        let revision = input
            .body_str("RevisionId")
            .or_else(|| input.query("RevisionId"));
        if op != "GetResourcePolicy" && revision.is_some_and(|r| rec.body["RevisionId"] != r) {
            return Err(stale_revision());
        }
        let document = |statements: Vec<Value>| {
            json!({"Version": "2012-10-17", "Id": "default", "Statement": statements}).to_string()
        };
        let none = || not_found("The resource you requested does not exist.".into());
        Ok(match op {
            "GetResourcePolicy" => {
                let found: Vec<Value> = statements.into_iter().filter(|s| mine(s)).collect();
                if found.is_empty() {
                    return Err(none());
                }
                OpOutput::json(json!({
                    "Policy": document(found),
                    "RevisionId": rec.body["RevisionId"],
                }))
            }
            "PutResourcePolicy" => {
                let sent = input.body_str("Policy").unwrap_or_default();
                if sent.len() > 20480 {
                    return Err(invalid("The policy is larger than 20 KB")
                        .with_code("PolicyLengthExceededException"));
                }
                let doc: Value = serde_json::from_str(sent)
                    .map_err(|_| invalid("The policy is not valid JSON"))?;
                let given = match &doc["Statement"] {
                    Value::Array(a) => a.clone(),
                    Value::Object(o) => vec![Value::Object(o.clone())],
                    _ => return Err(invalid("The policy has no statement")),
                };
                for s in &given {
                    let named = s["Resource"].as_str();
                    if !matches!(s["Effect"].as_str(), Some("Allow" | "Deny"))
                        || s.get("Principal").is_none()
                        || s.get("Action").is_none()
                        || named != Some(arn.as_str())
                    {
                        return Err(invalid(
                            "Each statement needs an Effect, Principal, Action and the request's ResourceArn as its Resource",
                        ));
                    }
                    let everyone = s["Principal"] == "*" || s["Principal"]["AWS"] == "*";
                    if s["Effect"] == "Allow" && everyone && s.get("Condition").is_none() {
                        return Err(CloudError::invalid(
                            "The policy grants public access, which is blocked",
                        )
                        .with_code("PublicPolicyException"));
                    }
                }
                statements.retain(|s| !mine(s));
                statements.extend(given.iter().cloned());
                let mut body = rec.body.clone();
                let next = self.host.ids.uuid().to_string();
                body["_policy"] = json!(statements);
                body["RevisionId"] = json!(next);
                self.save(ctx, rec, body)?;
                OpOutput::json(json!({"Policy": document(given), "RevisionId": next}))
            }
            _ => {
                if !statements.iter().any(mine) {
                    return Err(none());
                }
                statements.retain(|s| !mine(s));
                let mut body = rec.body.clone();
                body["_policy"] = json!(statements);
                body["RevisionId"] = json!(self.host.ids.uuid().to_string());
                self.save(ctx, rec, body)?;
                OpOutput::empty(204)
            }
        })
    }
}
