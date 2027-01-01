//! The CloudFormation operations: requests in, stack engine calls, XML out.

use crate::template::{self, Parameter};
use crate::types::{self, list, text};
use mcle_cloud_aws::targets;
use mcle_engine_stack::{
    ChangeAction, ChangeSet, NewStack, OnFailure, ResourceState, Stack, StackEngine, StackError,
    StackStatus, Update,
};
use mcle_sdk::{
    Body, CallTarget, CloudError, CloudId, Host, InternalCall, OpInput, Principal, RequestContext,
    ResourceId, Scope, DEPTH_HEADER,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

const PAGE: usize = 100;

pub fn stack_error(e: StackError) -> CloudError {
    let mut out = CloudError::invalid(e.message).with_code(e.code);
    out.http_status = 400;
    out
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationError")
}

pub(crate) fn coded(code: &str, message: impl Into<String>, status: u16) -> CloudError {
    let mut e = CloudError::invalid(message).with_code(code);
    e.http_status = status;
    e
}

fn aws_scope(scope: &Scope) -> (&str, &str) {
    match scope {
        Scope::Aws { account, region } => (account, region),
        _ => ("000000000000", "us-east-1"),
    }
}

fn flag(body: &Value, key: &str) -> bool {
    types::boolean(&body[key])
}

pub(crate) fn str_of<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body[key].as_str().filter(|s| !s.is_empty())
}

pub(crate) fn required<'a>(body: &'a Value, key: &str) -> Result<&'a str, CloudError> {
    str_of(body, key).ok_or_else(|| invalid(format!("{key} must not be null")))
}

/// Rejects arguments that would change what an operation does and are not implemented.
pub(crate) fn accept(body: &Value, supported: &[&str]) -> Result<(), CloudError> {
    let ignorable = [
        "Action",
        "Version",
        "ClientRequestToken",
        "ClientToken",
        "NextToken",
    ];
    for (k, v) in body.as_object().into_iter().flatten() {
        // Both deployment modes are the same here: a resource is ready once it is made.
        let mode_only =
            k == "DeploymentConfig" && v.as_object().is_some_and(|o| o.keys().all(|k| k == "Mode"));
        // Change sets here import nothing (a resource that already exists fails the
        // deployment) and do not describe what changes inside a nested stack.
        let off = matches!(
            k.as_str(),
            "ImportExistingResources" | "IncludeNestedStacks"
        );
        let empty =
            mode_only || off || v.as_str() == Some("") || v.as_array().is_some_and(Vec::is_empty);
        if !empty && !supported.contains(&k.as_str()) && !ignorable.contains(&k.as_str()) {
            return Err(invalid(format!("MCLE does not support the parameter {k}")));
        }
    }
    Ok(())
}

pub(crate) fn page(items: Vec<Value>, body: &Value, key: &str) -> Value {
    let from: usize = body["NextToken"]
        .as_str()
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    let total = items.len();
    let shown: Vec<Value> = items.into_iter().skip(from).take(PAGE).collect();
    let mut out = json!({ key: shown });
    if from + PAGE < total {
        out["NextToken"] = json!((from + PAGE).to_string());
    }
    out
}

/// A request as the operations see it.
pub struct Request<'a> {
    pub host: &'a Host,
    pub engine: &'a Arc<StackEngine>,
    pub ctx: &'a RequestContext,
    pub body: Value,
    pub depth: u8,
}

/// A template with everything a stack operation needs to run it.
pub(crate) struct Submission {
    pub(crate) source: Value,
    pub(crate) extra: Value,
    pub(crate) principal: Principal,
}

impl<'a> Request<'a> {
    pub fn new(
        host: &'a Host,
        engine: &'a Arc<StackEngine>,
        ctx: &'a RequestContext,
        input: OpInput,
    ) -> Self {
        let depth = input
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(DEPTH_HEADER))
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0);
        Request {
            host,
            engine,
            ctx,
            body: input.body,
            depth,
        }
    }

    async fn invoke(
        &self,
        service: &str,
        op: &str,
        path_params: Vec<(String, String)>,
        body: Value,
    ) -> Result<Body, CloudError> {
        let (account, region) = aws_scope(&self.ctx.scope);
        let origin = ResourceId::parse(&format!(
            "arn:aws:cloudformation:{region}:{account}:stack/-"
        ))
        .map_err(|_| CloudError::internal("stack ARN"))?;
        let raw = if body.is_null() {
            Vec::new()
        } else {
            body.to_string().into_bytes()
        };
        let out = self
            .host
            .invoker()?
            .call(InternalCall {
                cloud: CloudId::AWS,
                target: CallTarget::Op {
                    service: service.into(),
                    op: op.into(),
                    path_params,
                },
                sandbox: self.ctx.sandbox.clone(),
                principal: self.ctx.principal.clone(),
                scope: self.ctx.scope.clone(),
                query: Vec::new(),
                headers: Vec::new(),
                body,
                raw: raw.into(),
                origin,
                depth: self.depth + 1,
            })
            .await?;
        Ok(out.body)
    }

    /// The stack named by name or id; a deleted one only by id.
    fn stack(&self, name: &str) -> Result<Stack, CloudError> {
        let found = if name.starts_with("arn:") {
            self.engine
                .get(&self.ctx.sandbox, name)
                .filter(|s| s.scope.as_ref() == Some(&self.ctx.scope))
        } else {
            self.engine.find(&self.ctx.sandbox, &self.ctx.scope, name)
        };
        found.ok_or_else(|| invalid(format!("Stack with id {name} does not exist")))
    }

    fn named(&self) -> Result<Stack, CloudError> {
        self.stack(required(&self.body, "StackName")?)
    }

    /// Reads a template from this emulator's S3; no other URL is ever fetched.
    async fn fetch_template(&self, url: &str) -> Result<String, CloudError> {
        let bad = || invalid("TemplateURL must be a supported URL of an S3 object in MCLE");
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .ok_or_else(bad)?;
        let (authority, path) = rest.split_once('/').ok_or_else(bad)?;
        let path = path.split('?').next().unwrap_or_default();
        let host = authority.split(':').next().unwrap_or_default();
        let aws = host.ends_with(".amazonaws.com");
        let local = matches!(host, "localhost" | "127.0.0.1")
            || self
                .ctx
                .public_base_url
                .split("://")
                .nth(1)
                .is_some_and(|base| base.trim_end_matches('/') == authority);
        let (bucket, key) = match host.split_once(".s3") {
            Some((bucket, rest)) if aws && (rest.starts_with('.') || rest.starts_with('-')) => {
                (bucket, path)
            }
            _ if local || (aws && (host.starts_with("s3.") || host.starts_with("s3-"))) => {
                path.split_once('/').ok_or_else(bad)?
            }
            _ => return Err(bad()),
        };
        let params = vec![
            ("Bucket".to_string(), bucket.to_string()),
            ("Key".to_string(), percent_decode(key)),
        ];
        let body = self
            .invoke("s3", "GetObject", params, Value::Null)
            .await
            .map_err(|e| invalid(format!("S3 error: {}", e.message)))?;
        match body {
            Body::Bytes { data, .. } => String::from_utf8(data.to_vec()).map_err(|_| bad()),
            Body::Text { data, .. } => Ok(data),
            Body::Json(v) => Ok(v.to_string()),
            Body::Empty => Ok(String::new()),
        }
    }

    /// The template the request names, or the previous one if it asks for that.
    async fn template_body(&self, current: Option<&Stack>) -> Result<String, CloudError> {
        let given = [
            str_of(&self.body, "TemplateBody"),
            str_of(&self.body, "TemplateURL"),
        ];
        let previous = flag(&self.body, "UsePreviousTemplate");
        match (given, previous) {
            ([Some(body), None], false) => Ok(body.to_string()),
            ([None, Some(url)], false) => self.fetch_template(url).await,
            ([None, None], true) => current
                .and_then(|s| s.source["body"].as_str())
                .map(str::to_string)
                .ok_or_else(|| invalid("There is no previous template to use")),
            _ => Err(invalid(
                "Exactly one of TemplateBody, TemplateURL or UsePreviousTemplate must be given",
            )),
        }
    }

    /// Parameter values as given, defaulted or carried over, with SSM parameters looked up.
    async fn parameters(
        &self,
        template: &Map<String, Value>,
        current: Option<&Stack>,
    ) -> Result<(Map<String, Value>, Vec<Value>), CloudError> {
        let declared = template::parameters(template).map_err(stack_error)?;
        let given: BTreeMap<String, &Value> = list(&self.body["Parameters"])
            .map(|p| (text(&p["ParameterKey"]), p))
            .collect();
        let unknown: Vec<&str> = given
            .keys()
            .filter(|k| declared.iter().all(|d| &d.key != *k))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            return Err(invalid(format!(
                "Parameters: [{}] do not exist in the template",
                unknown.join(", ")
            )));
        }
        let previous = |key: &str| {
            list(current.map_or(&Value::Null, |s| &s.extra["Parameters"]))
                .find(|p| p["ParameterKey"] == key)
                .map(|p| text(&p["ParameterValue"]))
        };
        let mut values = Map::new();
        let mut echoed = Vec::new();
        let mut missing = Vec::new();
        for p in &declared {
            let value = match given.get(&p.key) {
                Some(g) if types::boolean(&g["UsePreviousValue"]) => {
                    Some(previous(&p.key).ok_or_else(|| {
                        invalid(format!("Parameters: [{}] must have values", p.key))
                    })?)
                }
                Some(g) => Some(text(&g["ParameterValue"])),
                None => p.default.clone(),
            };
            let Some(value) = value else {
                missing.push(p.key.clone());
                continue;
            };
            let (resolved, echo) = self.resolve_parameter(template, p, &value).await?;
            values.insert(p.key.clone(), resolved.clone());
            let mut entry = json!({"ParameterKey": p.key, "ParameterValue": value});
            if echo {
                entry["ResolvedValue"] = resolved;
            }
            echoed.push(entry);
        }
        if !missing.is_empty() {
            return Err(invalid(format!(
                "Parameters: [{}] must have values",
                missing.join(", ")
            )));
        }
        Ok((values, echoed))
    }

    async fn resolve_parameter(
        &self,
        template: &Map<String, Value>,
        p: &Parameter,
        value: &str,
    ) -> Result<(Value, bool), CloudError> {
        if p.type_name.starts_with("AWS::SSM::Parameter::") {
            let unavailable = |why: String| {
                invalid(format!(
                    "Unable to fetch parameters [{value}] from parameter store for this account. {why}"
                ))
            };
            let out = self
                .invoke("ssm", "GetParameter", Vec::new(), json!({ "Name": value }))
                .await
                .map_err(|e| unavailable(e.message))?;
            let Body::Json(v) = out else {
                return Err(unavailable(String::new()));
            };
            let resolved = text(&v["Parameter"]["Value"]);
            template::constrain(template, p, &resolved).map_err(stack_error)?;
            return Ok((json!(resolved), true));
        }
        template::constrain(template, p, value).map_err(stack_error)?;
        Ok(match p.type_name.as_str() {
            "CommaDelimitedList" | "List<Number>" => (
                json!(value.split(',').map(str::trim).collect::<Vec<_>>()),
                false,
            ),
            _ => (json!(value), false),
        })
    }

    fn capabilities(&self, template: &Map<String, Value>) -> Result<(), CloudError> {
        let given: Vec<String> = list(&self.body["Capabilities"]).map(text).collect();
        // A change set shows what a transform produced, so only a direct create or update has to
        // acknowledge it.
        if template.contains_key("Transform")
            && str_of(&self.body, "ChangeSetName").is_none()
            && !given.iter().any(|c| c == "CAPABILITY_AUTO_EXPAND")
        {
            return Err(coded(
                "InsufficientCapabilitiesException",
                "Requires capabilities : [CAPABILITY_AUTO_EXPAND]",
                400,
            ));
        }
        let needed = needed_capability(template);
        let ok = match needed {
            None => true,
            Some("CAPABILITY_IAM") => given
                .iter()
                .any(|c| c == "CAPABILITY_IAM" || c == "CAPABILITY_NAMED_IAM"),
            Some(c) => given.iter().any(|g| g == c),
        };
        match needed {
            Some(c) if !ok => Err(coded(
                "InsufficientCapabilitiesException",
                format!("Requires capabilities : [{c}]"),
                400,
            )),
            _ => Ok(()),
        }
    }

    pub(crate) fn passed_role(&self, arn: &str) -> Principal {
        let (account, region) = aws_scope(&self.ctx.scope);
        let mut principal = targets::session_principal(
            arn,
            "cloudformation",
            "AWSCloudFormation",
            account.to_string(),
            region.to_string(),
        );
        principal.cloud = self.ctx.principal.cloud.clone();
        principal
    }

    /// The principal resources are created as: the caller, or the role it may pass.
    async fn principal(&self, current: Option<&Stack>) -> Result<(Principal, Value), CloudError> {
        let previous = current
            .and_then(|s| str_of(&s.extra, "RoleARN"))
            .map(str::to_string);
        let given = str_of(&self.body, "RoleARN").map(str::to_string);
        if let Some(arn) = &given {
            let name = arn.rsplit('/').next().unwrap_or_default();
            // Internal only: IAM authorizes `iam:PassRole` for the caller and checks the trust.
            self.invoke(
                "iam",
                "PassRole",
                Vec::new(),
                json!({"RoleArn": arn, "RoleName": name,
                    "PassedToService": "cloudformation.amazonaws.com"}),
            )
            .await?;
        }
        let Some(arn) = given.or(previous) else {
            return Ok((self.ctx.principal.clone(), Value::Null));
        };
        Ok((self.passed_role(&arn), json!(arn)))
    }

    pub(crate) async fn submission(
        &self,
        current: Option<&Stack>,
    ) -> Result<Submission, CloudError> {
        let body = self.template_body(current).await?;
        let template = template::parse(&body).map_err(stack_error)?;
        let (values, parameters) = self.parameters(&template, current).await?;
        self.capabilities(&template)?;
        let (principal, role) = self.principal(current).await?;
        let kept = |key: &str| match (&self.body[key], current) {
            (Value::Null, Some(s)) => s.extra[key].clone(),
            (Value::Array(a), _) => Value::Array(a.clone()),
            _ => json!([]),
        };
        let mut extra = json!({
            "Parameters": parameters,
            "Tags": kept("Tags"),
            "Capabilities": kept("Capabilities"),
            "DisableRollback": flag(&self.body, "DisableRollback"),
        });
        if !role.is_null() {
            extra["RoleARN"] = role;
        }
        if let Some(d) = template.get("Description") {
            extra["Description"] = d.clone();
        }
        Ok(Submission {
            source: json!({"body": body, "values": values}),
            extra,
            principal,
        })
    }

    pub(crate) fn new_stack(&self, name: &str, s: Submission) -> Result<NewStack, CloudError> {
        let valid = name.len() <= 128
            && name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !valid {
            return Err(invalid(format!(
                "1 validation error detected: Value '{name}' at 'stackName' failed to satisfy constraint: Member must satisfy regular expression pattern: [a-zA-Z][-a-zA-Z0-9]*"
            )));
        }
        let (account, region) = aws_scope(&self.ctx.scope);
        Ok(NewStack {
            id: format!(
                "arn:aws:cloudformation:{region}:{account}:stack/{name}/{}",
                self.host.ids.uuid()
            ),
            name: name.to_string(),
            scope: self.ctx.scope.clone(),
            source: s.source,
            extra: s.extra,
            settings: json!({"termination_protection": flag(&self.body, "EnableTerminationProtection")}),
            principal: s.principal,
            depth: self.depth,
        })
    }

    fn on_failure(&self) -> Result<OnFailure, CloudError> {
        let disabled = flag(&self.body, "DisableRollback");
        match str_of(&self.body, "OnFailure") {
            Some(_) if disabled => Err(invalid(
                "You can specify either DisableRollback or OnFailure, but not both",
            )),
            Some("DO_NOTHING") => Ok(OnFailure::Keep),
            Some("DELETE") => Ok(OnFailure::Delete),
            Some("ROLLBACK") => Ok(OnFailure::Rollback),
            Some(other) => Err(invalid(format!("Unknown OnFailure value {other}"))),
            None if disabled => Ok(OnFailure::Keep),
            None => Ok(OnFailure::Rollback),
        }
    }

    pub async fn create_stack(&self) -> Result<Value, CloudError> {
        accept(
            &self.body,
            &[
                "StackName",
                "TemplateBody",
                "TemplateURL",
                "Parameters",
                "Capabilities",
                "Tags",
                "RoleARN",
                "OnFailure",
                "DisableRollback",
                "TimeoutInMinutes",
                "EnableTerminationProtection",
            ],
        )?;
        let name = required(&self.body, "StackName")?;
        let on_failure = self.on_failure()?;
        let submission = self.submission(None).await?;
        let new = self.new_stack(name, submission)?;
        let stack = self
            .engine
            .create(&self.ctx.sandbox, new, on_failure)
            .map_err(stack_error)?;
        Ok(json!({"StackId": stack.id}))
    }

    pub(crate) fn unchanged(&self, stack: &Stack, s: &Submission) -> Result<bool, CloudError> {
        let outputs = |source: &Value| {
            source["body"]
                .as_str()
                .and_then(|b| template::parse(b).ok())
                .and_then(|t| t.get("Outputs").cloned())
        };
        let changes = self
            .engine
            .plan(&self.ctx.sandbox, stack, &s.source, &s.extra)
            .map_err(stack_error)?;
        Ok(changes.is_empty()
            && outputs(&stack.source) == outputs(&s.source)
            && stack.extra["Tags"] == s.extra["Tags"])
    }

    pub async fn update_stack(&self) -> Result<Value, CloudError> {
        accept(
            &self.body,
            &[
                "StackName",
                "TemplateBody",
                "TemplateURL",
                "UsePreviousTemplate",
                "Parameters",
                "Capabilities",
                "Tags",
                "RoleARN",
                "DisableRollback",
            ],
        )?;
        let stack = self.named()?;
        let submission = self.submission(Some(&stack)).await?;
        if stack.status != StackStatus::ReviewInProgress && self.unchanged(&stack, &submission)? {
            return Err(invalid("No updates are to be performed."));
        }
        if stack.status == StackStatus::ReviewInProgress {
            return Err(invalid(format!("Stack [{}] does not exist", stack.name)));
        }
        let on_failure = if flag(&self.body, "DisableRollback") {
            OnFailure::Keep
        } else {
            OnFailure::Rollback
        };
        let updated = self
            .engine
            .update(
                &self.ctx.sandbox,
                &stack.id,
                Update {
                    source: submission.source,
                    extra: submission.extra,
                    principal: submission.principal,
                    depth: self.depth,
                    on_failure,
                },
            )
            .map_err(stack_error)?;
        Ok(json!({"StackId": updated.id}))
    }

    pub async fn delete_stack(&self) -> Result<Value, CloudError> {
        accept(&self.body, &["StackName", "RetainResources", "RoleARN"])?;
        let name = required(&self.body, "StackName")?;
        let Ok(stack) = self.stack(name) else {
            return Ok(json!({}));
        };
        if types::boolean(&stack.settings["termination_protection"]) {
            return Err(invalid(format!(
                "Stack [{}] cannot be deleted while TerminationProtection is enabled",
                stack.name
            )));
        }
        let (principal, _) = self.principal(Some(&stack)).await?;
        let retain = list(&self.body["RetainResources"]).map(text).collect();
        self.engine
            .delete(&self.ctx.sandbox, &stack.id, principal, self.depth, retain)
            .map_err(stack_error)?;
        Ok(json!({}))
    }

    pub fn cancel_update(&self) -> Result<Value, CloudError> {
        let stack = self.named()?;
        self.engine
            .cancel(&self.ctx.sandbox, &stack.id)
            .map_err(stack_error)?;
        Ok(json!({}))
    }

    pub async fn continue_rollback(&self) -> Result<Value, CloudError> {
        accept(&self.body, &["StackName", "RoleARN", "ResourcesToSkip"])?;
        let stack = self.named()?;
        let (principal, _) = self.principal(Some(&stack)).await?;
        let skip: Vec<String> = list(&self.body["ResourcesToSkip"]).map(text).collect();
        self.engine
            .continue_rollback(&self.ctx.sandbox, &stack.id, principal, self.depth, &skip)
            .map_err(stack_error)?;
        Ok(json!({}))
    }

    pub fn termination_protection(&self) -> Result<Value, CloudError> {
        let stack = self.named()?;
        let on = flag(&self.body, "EnableTerminationProtection");
        self.engine.set_settings(
            &self.ctx.sandbox,
            &stack.id,
            json!({ "termination_protection": on }),
        );
        Ok(json!({"StackId": stack.id}))
    }

    fn describe(&self, s: &Stack) -> Value {
        let template = s.source["body"]
            .as_str()
            .and_then(|b| template::parse(b).ok())
            .unwrap_or_default();
        let secret: Vec<String> = template::parameters(&template)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.no_echo)
            .map(|p| p.key)
            .collect();
        let parameters: Vec<Value> = list(&s.extra["Parameters"])
            .map(|p| {
                let mut p = p.clone();
                if secret.iter().any(|k| p["ParameterKey"] == k.as_str()) {
                    p["ParameterValue"] = json!("****");
                }
                p
            })
            .collect();
        let outputs: Vec<Value> = s
            .outputs
            .iter()
            .map(|o| {
                let mut out = json!({"OutputKey": o.key, "OutputValue": o.value});
                if let Some(d) = &o.description {
                    out["Description"] = json!(d);
                }
                if let Some(e) = &o.export {
                    out["ExportName"] = json!(e);
                }
                out
            })
            .collect();
        let mut out = json!({
            "StackId": s.id,
            "StackName": s.name,
            "CreationTime": s.created,
            "StackStatus": s.status.as_str(),
            "DisableRollback": types::boolean(&s.extra["DisableRollback"]),
            "NotificationARNs": [],
            "Parameters": parameters,
            "Outputs": outputs,
            "Capabilities": s.extra["Capabilities"],
            "Tags": s.extra["Tags"],
            "EnableTerminationProtection": types::boolean(&s.settings["termination_protection"]),
            "DriftInformation": {"StackDriftStatus": "NOT_CHECKED"},
        });
        for (key, value) in [
            ("StackStatusReason", json!(s.reason)),
            ("LastUpdatedTime", json!(s.updated)),
            ("DeletionTime", json!(s.deleted)),
            ("RoleARN", s.extra["RoleARN"].clone()),
            ("Description", s.extra["Description"].clone()),
        ] {
            if !value.is_null() && value != "" {
                out[key] = value;
            }
        }
        out
    }

    fn live(&self) -> Vec<Stack> {
        let mut all = self.engine.list(&self.ctx.sandbox);
        all.retain(|s| s.scope.as_ref() == Some(&self.ctx.scope));
        all.sort_by(|a, b| b.created.cmp(&a.created).then(b.id.cmp(&a.id)));
        all
    }

    pub fn describe_stacks(&self) -> Result<Value, CloudError> {
        let stacks: Vec<Value> = match str_of(&self.body, "StackName") {
            Some(name) => vec![self.describe(&self.stack(name)?)],
            None => self
                .live()
                .iter()
                .filter(|s| s.status != StackStatus::DeleteComplete)
                .map(|s| self.describe(s))
                .collect(),
        };
        Ok(page(stacks, &self.body, "Stacks"))
    }

    pub fn list_stacks(&self) -> Result<Value, CloudError> {
        let filter: Vec<String> = list(&self.body["StackStatusFilter"]).map(text).collect();
        let stacks = self
            .live()
            .iter()
            .filter(|s| filter.is_empty() || filter.contains(&s.status.as_str()))
            .map(|s| {
                let mut out = self.describe(s);
                if let Some(o) = out.as_object_mut() {
                    let description = o.remove("Description");
                    o.retain(|k, _| {
                        matches!(
                            k.as_str(),
                            "StackId"
                                | "StackName"
                                | "CreationTime"
                                | "LastUpdatedTime"
                                | "DeletionTime"
                                | "StackStatus"
                                | "StackStatusReason"
                        )
                    });
                    if let Some(d) = description {
                        o.insert("TemplateDescription".into(), d);
                    }
                }
                out
            })
            .collect();
        Ok(page(stacks, &self.body, "StackSummaries"))
    }

    pub fn events(&self) -> Result<Value, CloudError> {
        let stack = self.named()?;
        let events = self
            .engine
            .events(&self.ctx.sandbox, &stack.id)
            .into_iter()
            .rev()
            .map(|e| {
                let mut out = json!({
                    "StackId": stack.id,
                    "StackName": stack.name,
                    "EventId": e.id,
                    "LogicalResourceId": e.logical_id,
                    "PhysicalResourceId": e.physical_id,
                    "ResourceType": e.type_name,
                    "ResourceStatus": e.status,
                    "Timestamp": e.time,
                });
                if !e.reason.is_empty() {
                    out["ResourceStatusReason"] = json!(e.reason);
                }
                out
            })
            .collect();
        Ok(page(events, &self.body, "StackEvents"))
    }

    fn resource(stack: &Stack, id: &str, r: &ResourceState) -> Value {
        let mut out = json!({
            "StackId": stack.id,
            "StackName": stack.name,
            "LogicalResourceId": id,
            "ResourceType": if r.built_type.is_empty() { &r.decl.type_name } else { &r.built_type },
            "ResourceStatus": r.status,
            "Timestamp": r.updated,
            "LastUpdatedTimestamp": r.updated,
            "DriftInformation": {"StackResourceDriftStatus": "NOT_CHECKED"},
        });
        if let Some(p) = &r.physical {
            out["PhysicalResourceId"] = json!(p.id);
        }
        if !r.reason.is_empty() {
            out["ResourceStatusReason"] = json!(r.reason);
        }
        out
    }

    fn resources(stack: &Stack) -> impl Iterator<Item = Value> + '_ {
        stack
            .resources
            .iter()
            .filter(|(_, r)| !r.status.is_empty())
            .map(|(id, r)| Self::resource(stack, id, r))
    }

    fn one_resource(stack: &Stack, id: &str) -> Result<Value, CloudError> {
        stack
            .resources
            .get(id)
            .map(|r| Self::resource(stack, id, r))
            .ok_or_else(|| {
                invalid(format!(
                    "Resource {id} does not exist for stack {}",
                    stack.name
                ))
            })
    }

    pub fn describe_resource(&self) -> Result<Value, CloudError> {
        let stack = self.named()?;
        let id = required(&self.body, "LogicalResourceId")?;
        Ok(json!({"StackResourceDetail": Self::one_resource(&stack, id)?}))
    }

    pub fn describe_resources(&self) -> Result<Value, CloudError> {
        let logical = str_of(&self.body, "LogicalResourceId");
        let physical = str_of(&self.body, "PhysicalResourceId");
        let stack = match (str_of(&self.body, "StackName"), physical) {
            (Some(name), None) => self.stack(name)?,
            (None, Some(id)) => self
                .live()
                .into_iter()
                .find(|s| {
                    s.status != StackStatus::DeleteComplete
                        && s.resources
                            .values()
                            .any(|r| r.physical.as_ref().is_some_and(|p| p.id == id))
                })
                .ok_or_else(|| invalid(format!("Stack for {id} does not exist")))?,
            _ => {
                return Err(invalid(
                    "Exactly one of StackName and PhysicalResourceId must be given",
                ))
            }
        };
        let all = match logical {
            Some(id) => vec![Self::one_resource(&stack, id)?],
            None => Self::resources(&stack).collect(),
        };
        Ok(json!({ "StackResources": all }))
    }

    pub fn list_resources(&self) -> Result<Value, CloudError> {
        let stack = self.named()?;
        let all = Self::resources(&stack).collect();
        Ok(page(all, &self.body, "StackResourceSummaries"))
    }

    pub fn get_template(&self) -> Result<Value, CloudError> {
        let source = match str_of(&self.body, "ChangeSetName") {
            Some(_) => self.change_set()?.1.source,
            None => self.named()?.source,
        };
        let mut body = source["body"].as_str().unwrap_or("{}").to_string();
        if str_of(&self.body, "TemplateStage") != Some("Original") {
            let parsed = template::parse(&body).map_err(stack_error)?;
            if parsed.contains_key("Transform") {
                let mut parsed = parsed;
                parsed.remove("Transform");
                body = Value::Object(parsed).to_string();
            }
        }
        Ok(json!({"TemplateBody": body, "StagesAvailable": ["Original", "Processed"]}))
    }

    /// The template of a request that only asks about it.
    async fn inspected(&self) -> Result<Map<String, Value>, CloudError> {
        let body = match str_of(&self.body, "StackName") {
            Some(name) => self.stack(name)?.source["body"]
                .as_str()
                .unwrap_or("{}")
                .to_string(),
            None => self.template_body(None).await?,
        };
        template::parse(&body).map_err(stack_error)
    }

    pub async fn validate_template(&self, summary: bool) -> Result<Value, CloudError> {
        let template = self.inspected().await?;
        let declared = template::parameters(&template).map_err(stack_error)?;
        let parameters: Vec<Value> = declared
            .iter()
            .map(|p| {
                let mut out = json!({"ParameterKey": p.key, "NoEcho": p.no_echo});
                if let Some(d) = &p.default {
                    out["DefaultValue"] = json!(d);
                }
                if let Some(d) = &p.description {
                    out["Description"] = json!(d);
                }
                if summary {
                    out["ParameterType"] = json!(p.type_name);
                    if !p.allowed.is_empty() {
                        out["ParameterConstraints"] = json!({"AllowedValues": p.allowed});
                    }
                }
                out
            })
            .collect();
        let mut out = json!({ "Parameters": parameters });
        if let Some(c) = needed_capability(&template) {
            out["Capabilities"] = json!([c]);
            out["CapabilitiesReason"] = json!("The template creates IAM resources");
        }
        if let Some(t) = template.get("Transform") {
            let mut needed: Vec<&str> = needed_capability(&template).into_iter().collect();
            needed.push("CAPABILITY_AUTO_EXPAND");
            out["Capabilities"] = json!(needed);
            out["DeclaredTransforms"] = match t {
                Value::Array(a) => json!(a),
                one => json!([one]),
            };
        }
        if let Some(d) = template.get("Description") {
            out["Description"] = d.clone();
        }
        if summary {
            let types: Vec<Value> = template["Resources"]
                .as_object()
                .into_iter()
                .flat_map(Map::values)
                .map(|r| r["Type"].clone())
                .collect();
            out["ResourceTypes"] = json!(types);
            out["Version"] = json!(template
                .get("AWSTemplateFormatVersion")
                .map_or_else(|| "2010-09-09".to_string(), text));
            if let Some(m) = template.get("Metadata") {
                out["Metadata"] = json!(m.to_string());
            }
        }
        Ok(out)
    }

    pub async fn create_change_set(&self) -> Result<Value, CloudError> {
        accept(
            &self.body,
            &[
                "StackName",
                "ChangeSetName",
                "ChangeSetType",
                "Description",
                "TemplateBody",
                "TemplateURL",
                "UsePreviousTemplate",
                "Parameters",
                "Capabilities",
                "Tags",
                "RoleARN",
            ],
        )?;
        let name = required(&self.body, "StackName")?;
        let set_name = required(&self.body, "ChangeSetName")?.to_string();
        let kind = str_of(&self.body, "ChangeSetType").unwrap_or("UPDATE");
        let existing = self.stack(name).ok();
        let (stack, submission) = match kind {
            "UPDATE" => {
                let stack = existing
                    .filter(|s| s.status != StackStatus::ReviewInProgress)
                    .ok_or_else(|| invalid(format!("Stack [{name}] does not exist")))?;
                let submission = self.submission(Some(&stack)).await?;
                (stack, submission)
            }
            "CREATE" => {
                if existing
                    .as_ref()
                    .is_some_and(|s| s.status != StackStatus::ReviewInProgress)
                {
                    return Err(coded(
                        "AlreadyExistsException",
                        format!("Stack [{name}] already exists and cannot be created again with the changeSet [{set_name}]."),
                        400,
                    ));
                }
                let submission = self.submission(None).await?;
                let stack = match existing {
                    Some(s) => s,
                    None => {
                        let new = self.new_stack(
                            name,
                            Submission {
                                source: submission.source.clone(),
                                extra: submission.extra.clone(),
                                principal: submission.principal.clone(),
                            },
                        )?;
                        // A template that cannot deploy must not leave a stack behind.
                        let probe = Stack {
                            id: new.id.clone(),
                            name: new.name.clone(),
                            scope: Some(new.scope.clone()),
                            ..Default::default()
                        };
                        self.engine
                            .plan(&self.ctx.sandbox, &probe, &new.source, &new.extra)
                            .map_err(stack_error)?;
                        self.engine
                            .review(&self.ctx.sandbox, new)
                            .map_err(stack_error)?
                    }
                };
                (stack, submission)
            }
            "IMPORT" => return Err(invalid("MCLE does not support importing resources")),
            other => return Err(invalid(format!("Unknown ChangeSetType {other}"))),
        };
        if self
            .engine
            .change_sets(&self.ctx.sandbox, &stack.id)
            .iter()
            .any(|c| c.name == set_name)
        {
            return Err(coded(
                "AlreadyExistsException",
                format!("ChangeSet [{set_name}] already exists"),
                400,
            ));
        }
        let changes = self
            .engine
            .plan(
                &self.ctx.sandbox,
                &stack,
                &submission.source,
                &submission.extra,
            )
            .map_err(stack_error)?;
        let empty =
            stack.status != StackStatus::ReviewInProgress && self.unchanged(&stack, &submission)?;
        let (account, region) = aws_scope(&self.ctx.scope);
        let id = format!(
            "arn:aws:cloudformation:{region}:{account}:changeSet/{set_name}/{}",
            self.host.ids.uuid()
        );
        let mut extra = submission.extra;
        extra["Empty"] = json!(empty);
        if let Some(d) = str_of(&self.body, "Description") {
            extra["ChangeSetDescription"] = json!(d);
        }
        let set = ChangeSet {
            id: id.clone(),
            name: set_name,
            stack_id: stack.id.clone(),
            revision: stack.revision,
            source: submission.source,
            extra,
            changes,
            created: self
                .host
                .clock
                .now()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default(),
            executed: false,
        };
        self.engine
            .save_change_set(&self.ctx.sandbox, &set)
            .map_err(stack_error)?;
        Ok(json!({"Id": id, "StackId": stack.id}))
    }

    /// The change set named by id, or by name within `StackName`.
    fn change_set(&self) -> Result<(Stack, ChangeSet), CloudError> {
        let name = required(&self.body, "ChangeSetName")?;
        let missing = || {
            coded(
                "ChangeSetNotFound",
                format!("ChangeSet [{name}] does not exist"),
                404,
            )
        };
        let stack = match str_of(&self.body, "StackName") {
            Some(s) => self.stack(s)?,
            None if name.starts_with("arn:") => self
                .live()
                .into_iter()
                .find(|s| {
                    self.engine
                        .change_sets(&self.ctx.sandbox, &s.id)
                        .iter()
                        .any(|c| c.id == name)
                })
                .ok_or_else(missing)?,
            None => return Err(invalid("StackName must be specified")),
        };
        let set = self
            .engine
            .change_sets(&self.ctx.sandbox, &stack.id)
            .into_iter()
            .find(|c| c.id == name || c.name == name)
            .ok_or_else(missing)?;
        Ok((stack, set))
    }

    fn set_summary(stack: &Stack, c: &ChangeSet) -> Value {
        let empty = types::boolean(&c.extra["Empty"]);
        let execution = match () {
            () if empty => "UNAVAILABLE",
            () if c.executed => "EXECUTE_COMPLETE",
            () if c.revision != stack.revision => "OBSOLETE",
            () => "AVAILABLE",
        };
        let mut out = json!({
            "ChangeSetId": c.id,
            "ChangeSetName": c.name,
            "StackId": stack.id,
            "StackName": stack.name,
            "CreationTime": c.created,
            "Status": if empty { "FAILED" } else { "CREATE_COMPLETE" },
            "ExecutionStatus": execution,
        });
        if empty {
            out["StatusReason"] = json!("The submitted information didn't contain changes. Submit different information to create a change set.");
        }
        if let Some(d) = c.extra.get("ChangeSetDescription") {
            out["Description"] = d.clone();
        }
        out
    }

    pub fn describe_change_set(&self) -> Result<Value, CloudError> {
        let (stack, c) = self.change_set()?;
        let changes: Vec<Value> = c
            .changes
            .iter()
            .filter(|_| !types::boolean(&c.extra["Empty"]))
            .map(|x| {
                let mut change = json!({
                    "Action": match x.action {
                        ChangeAction::Add => "Add",
                        ChangeAction::Modify => "Modify",
                        ChangeAction::Remove => "Remove",
                    },
                    "LogicalResourceId": x.logical_id,
                    "ResourceType": x.type_name,
                    "Scope": if x.properties.is_empty() { json!([]) } else { json!(["Properties"]) },
                    "Details": x.properties.iter().map(|(name, replaces)| json!({
                        "ChangeSource": "DirectModification",
                        "Evaluation": if replaces.is_some() { "Static" } else { "Dynamic" },
                        "Target": {
                            "Attribute": "Properties",
                            "Name": name,
                            "RequiresRecreation": match replaces {
                                Some(true) => "Always",
                                Some(false) => "Never",
                                None => "Conditionally",
                            },
                        },
                    })).collect::<Vec<_>>(),
                });
                if let Some(p) = &x.physical_id {
                    change["PhysicalResourceId"] = json!(p);
                }
                if let Some(r) = x.replacement {
                    change["Replacement"] = json!(match r {
                        Some(true) => "True",
                        Some(false) => "False",
                        None => "Conditional",
                    });
                }
                json!({"Type": "Resource", "ResourceChange": change})
            })
            .collect();
        let mut out = Self::set_summary(&stack, &c);
        out["Changes"] = json!(changes);
        out["Parameters"] = c.extra["Parameters"].clone();
        out["Capabilities"] = c.extra["Capabilities"].clone();
        out["Tags"] = c.extra["Tags"].clone();
        out["NotificationARNs"] = json!([]);
        Ok(out)
    }

    pub fn list_change_sets(&self) -> Result<Value, CloudError> {
        let stack = self.named()?;
        let all = self
            .engine
            .change_sets(&self.ctx.sandbox, &stack.id)
            .iter()
            .filter(|c| !c.executed)
            .map(|c| Self::set_summary(&stack, c))
            .collect();
        Ok(page(all, &self.body, "Summaries"))
    }

    pub async fn execute_change_set(&self) -> Result<Value, CloudError> {
        accept(
            &self.body,
            &["StackName", "ChangeSetName", "DisableRollback"],
        )?;
        let (stack, mut set) = self.change_set()?;
        if types::boolean(&set.extra["Empty"]) {
            return Err(coded(
                "InvalidChangeSetStatus",
                format!(
                    "ChangeSet [{}] cannot be executed in its current execution status of [UNAVAILABLE]",
                    set.id
                ),
                400,
            ));
        }
        let role = str_of(&set.extra, "RoleARN");
        // The role was passed when the change set was made; otherwise the executor acts.
        let principal = match role {
            Some(arn) => self.passed_role(arn),
            None => self.ctx.principal.clone(),
        };
        let on_failure = if flag(&self.body, "DisableRollback") {
            set.extra["DisableRollback"] = json!(true);
            OnFailure::Keep
        } else {
            OnFailure::Rollback
        };
        self.engine
            .execute_change_set(&self.ctx.sandbox, &set, principal, self.depth, on_failure)
            .map_err(stack_error)?;
        for c in self.engine.change_sets(&self.ctx.sandbox, &stack.id) {
            if c.id != set.id {
                self.engine.delete_change_set(&self.ctx.sandbox, &c.id);
            }
        }
        Ok(json!({}))
    }

    /// Deleting a change set that is not there succeeds, as long as its stack is.
    pub fn delete_change_set(&self) -> Result<Value, CloudError> {
        match self.change_set() {
            Ok((_, set)) => self.engine.delete_change_set(&self.ctx.sandbox, &set.id),
            Err(e) if e.code == "ChangeSetNotFound" => {}
            Err(e) => return Err(e),
        }
        Ok(json!({}))
    }

    pub fn list_exports(&self) -> Result<Value, CloudError> {
        let exports = self
            .engine
            .exports(&self.ctx.sandbox, &self.ctx.scope)
            .into_iter()
            .map(|(name, (value, stack))| {
                json!({"Name": name, "Value": value, "ExportingStackId": stack})
            })
            .collect();
        Ok(page(exports, &self.body, "Exports"))
    }

    pub fn list_imports(&self) -> Result<Value, CloudError> {
        let name = required(&self.body, "ExportName")?;
        let users = self
            .engine
            .importers(&self.ctx.sandbox, &self.ctx.scope, name);
        if users.is_empty() {
            return Err(invalid(format!(
                "Export '{name}' is not imported by any stack."
            )));
        }
        Ok(page(
            users.into_iter().map(Value::from).collect(),
            &self.body,
            "Imports",
        ))
    }
}

/// The capability a template needs acknowledged before it may create identities.
fn needed_capability(template: &Map<String, Value>) -> Option<&'static str> {
    let mut needed = None;
    let resources = template.get("Resources").and_then(Value::as_object);
    for r in resources.into_iter().flat_map(Map::values) {
        let kind = r["Type"].as_str().unwrap_or_default();
        if !kind.starts_with("AWS::IAM::") {
            continue;
        }
        needed.get_or_insert("CAPABILITY_IAM");
        let named = ["RoleName", "ManagedPolicyName", "UserName", "GroupName"];
        if named.iter().any(|k| !r["Properties"][k].is_null()) {
            needed = Some("CAPABILITY_NAMED_IAM");
        }
    }
    needed
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| s.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
