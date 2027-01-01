//! Stack sets with self-managed permissions. Each stack instance is a real stack of the stack
//! engine in its account and region; operations start together and their results are read from
//! those stacks.

use crate::api::{self, coded, invalid, page, required, str_of, Request};
use crate::types::{self, list, text};
use mcle_engine_stack::{OnFailure, Stack, StackStatus, Update};
use mcle_sdk::{CloudError, OpInput, RequestContext, Scope, Store};
use serde_json::{json, Map, Value};
use std::sync::{Mutex, PoisonError};
use time::format_description::well_known::Rfc3339;

const SETS: &str = "cloudformation-stacksets";
const EXEC_ROLE: &str = "AWSCloudFormationStackSetExecutionRole";
const ADMIN_ROLE: &str = "AWSCloudFormationStackSetAdministrationRole";

// One change at a time: a set's record is read, changed and written back.
static TURN: Mutex<()> = Mutex::new(());

fn not_found(name: &str) -> CloudError {
    coded(
        "StackSetNotFoundException",
        format!("StackSet {name} not found"),
        404,
    )
}

fn account_region(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn strings(v: &Value) -> Vec<String> {
    list(v).map(text).collect()
}

/// Refuses the arguments of organization-managed stack sets and the ones not implemented.
fn self_managed(body: &Value) -> Result<(), CloudError> {
    if str_of(body, "PermissionModel").is_some_and(|m| m != "SELF_MANAGED") {
        return Err(invalid(
            "MCLE supports only the SELF_MANAGED permission model",
        ));
    }
    if str_of(body, "CallAs").is_some_and(|c| c != "SELF") {
        return Err(invalid("MCLE supports only CallAs SELF"));
    }
    for k in ["AutoDeployment", "DeploymentTargets", "StackId"] {
        if !body[k].is_null() {
            return Err(invalid(format!("MCLE does not support the parameter {k}")));
        }
    }
    if types::boolean(&body["ManagedExecution"]["Active"]) {
        return Err(invalid("MCLE does not support managed execution"));
    }
    Ok(())
}

/// How many instances of a region may fail before an operation has failed.
fn tolerance(body: &Value, per_region: usize) -> Result<usize, CloudError> {
    let prefs = &body["OperationPreferences"];
    let number = |k: &str| match &prefs[k] {
        Value::Null => Ok(None),
        v => text(v)
            .parse::<usize>()
            .map(Some)
            .map_err(|_| invalid(format!("{k} must be a number"))),
    };
    let count = number("FailureToleranceCount")?;
    let percent = number("FailureTolerancePercentage")?;
    match (count, percent) {
        (Some(_), Some(_)) => Err(invalid(
            "Specify only one of FailureToleranceCount and FailureTolerancePercentage",
        )),
        (Some(c), None) => Ok(c),
        (None, Some(p)) if p <= 100 => Ok(per_region * p / 100),
        (None, Some(_)) => Err(invalid("FailureTolerancePercentage must be at most 100")),
        (None, None) => Ok(0),
    }
}

fn targets(body: &Value) -> Result<(Vec<String>, Vec<String>), CloudError> {
    let accounts = strings(&body["Accounts"]);
    let regions = strings(&body["Regions"]);
    if accounts.is_empty() || regions.is_empty() {
        return Err(invalid("Accounts and Regions are required"));
    }
    if accounts
        .iter()
        .any(|a| a.len() != 12 || !a.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(invalid("Accounts must be 12 digit account ids"));
    }
    if accounts.len() * regions.len() > 200 {
        return Err(invalid("Too many stack instances in one operation"));
    }
    Ok((accounts, regions))
}

fn matches_instance(i: &Value, account: &str, region: &str) -> bool {
    i["account"] == account && i["region"] == region
}

fn instance_view(set: &Value, i: &Value) -> Value {
    let mut out = json!({
        "StackSetId": set["id"], "Account": i["account"], "Region": i["region"],
        "Status": i["status"], "StackInstanceStatus": {"DetailedStatus": i["detailed"]},
        "DriftStatus": "NOT_CHECKED", "ParameterOverrides": i["overrides"],
    });
    if !i["stackId"].is_null() {
        out["StackId"] = i["stackId"].clone();
    }
    if !i["reason"].is_null() {
        out["StatusReason"] = i["reason"].clone();
    }
    out
}

impl Request<'_> {
    fn sets(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), SETS)
    }

    fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn set_prefix(&self) -> String {
        let (account, region) = account_region(self.ctx);
        format!("{account}/{region}/")
    }

    fn save_set(&self, set: &Value) -> Result<(), CloudError> {
        let key = format!("{}{}", self.set_prefix(), set["id"].as_str().unwrap_or(""));
        self.sets()
            .put(&self.ctx.sandbox, &key, set)
            .map_err(|e| CloudError::internal(e.to_string()))
    }

    fn all_sets(&self) -> Vec<Value> {
        let mut all: Vec<Value> = self
            .sets()
            .list(&self.ctx.sandbox, &self.set_prefix())
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        all.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        all
    }

    /// The active set of that name or id, its operations brought up to date. The caller holds
    /// `TURN`.
    fn set(&self) -> Result<Value, CloudError> {
        let name = required(&self.body, "StackSetName")?;
        let mut set = self
            .all_sets()
            .into_iter()
            .find(|s| s["status"] == "ACTIVE" && (s["name"] == name || s["id"] == name))
            .ok_or_else(|| not_found(name))?;
        if self.settle(&mut set) {
            self.save_set(&set)?;
        }
        Ok(set)
    }

    fn stack_of(&self, id: &Value) -> Option<Stack> {
        self.engine.get(&self.ctx.sandbox, id.as_str()?)
    }

    /// Records the results of running operations whose stacks have finished.
    fn settle(&self, set: &mut Value) -> bool {
        let mut instances = set["instances"].as_array().cloned().unwrap_or_default();
        let mut operations = set["operations"].as_array().cloned().unwrap_or_default();
        let mut changed = false;
        for op in operations.iter_mut().filter(|o| o["status"] == "RUNNING") {
            let delete = op["action"] == "DELETE";
            let mut results = op["results"].as_array().cloned().unwrap_or_default();
            for r in results.iter_mut().filter(|r| r["status"] == "RUNNING") {
                let stack = self.stack_of(&r["stackId"]);
                if stack.as_ref().is_some_and(|s| s.status.in_progress()) {
                    continue;
                }
                let ok = stack.as_ref().is_some_and(|s| {
                    matches!(
                        (r["kind"].as_str(), s.status),
                        (Some("CREATE"), StackStatus::CreateComplete)
                            | (Some("UPDATE"), StackStatus::UpdateComplete)
                            | (Some("DELETE"), StackStatus::DeleteComplete)
                    )
                });
                changed = true;
                r["status"] = json!(if ok { "SUCCEEDED" } else { "FAILED" });
                if !ok {
                    r["reason"] = json!(stack
                        .as_ref()
                        .map_or_else(|| "The stack is gone".to_string(), |s| self.failure_of(s)));
                }
                let account = text(&r["account"]);
                let region = text(&r["region"]);
                let at = instances
                    .iter()
                    .position(|i| matches_instance(i, &account, &region));
                let Some(at) = at else { continue };
                if delete && ok {
                    instances.remove(at);
                    continue;
                }
                let i = &mut instances[at];
                i["status"] = json!(if ok { "CURRENT" } else { "OUTDATED" });
                i["detailed"] = json!(if ok { "SUCCEEDED" } else { "FAILED" });
                i["reason"] = r["reason"].clone();
                let gone = stack
                    .as_ref()
                    .is_none_or(|s| s.status == StackStatus::DeleteComplete);
                if gone && !ok {
                    i["stackId"] = Value::Null;
                }
            }
            if results.iter().all(|r| r["status"] != "RUNNING") {
                let allowed = op["tolerance"].as_u64().unwrap_or(0) as usize;
                let failed = |region: &Value| {
                    results
                        .iter()
                        .filter(|r| r["status"] == "FAILED" && r["region"] == *region)
                        .count()
                };
                let over = results.iter().any(|r| failed(&r["region"]) > allowed);
                op["status"] = json!(if over { "FAILED" } else { "SUCCEEDED" });
                op["ended"] = json!(self.now());
                changed = true;
            }
            op["results"] = json!(results);
        }
        if changed {
            set["instances"] = json!(instances);
            set["operations"] = json!(operations);
        }
        changed
    }

    fn failure_of(&self, stack: &Stack) -> String {
        self.engine
            .events(&self.ctx.sandbox, &stack.id)
            .into_iter()
            .find(|e| e.status.ends_with("FAILED") && !e.reason.is_empty())
            .map_or_else(
                || stack.reason.clone(),
                |e| format!("{}: {}", e.logical_id, e.reason),
            )
    }

    /// The id of a new operation, refused while another one runs.
    fn new_operation(&self, set: &Value) -> Result<String, CloudError> {
        let operations: Vec<&Value> = list(&set["operations"]).collect();
        let id = match str_of(&self.body, "OperationId") {
            Some(id) => {
                if operations.iter().any(|o| o["id"] == id) {
                    return Err(coded(
                        "OperationIdAlreadyExistsException",
                        format!("Operation {id} already exists"),
                        409,
                    ));
                }
                id.to_string()
            }
            None => self.host.ids.uuid().to_string(),
        };
        if operations.iter().any(|o| o["status"] == "RUNNING") {
            return Err(coded(
                "OperationInProgressException",
                "Another Operation on the StackSet is in progress",
                409,
            ));
        }
        Ok(id)
    }

    /// A request as if made in `account` and `region`, carrying `body`.
    fn there(&self, account: &str, region: &str) -> RequestContext {
        let mut ctx = self.ctx.clone();
        ctx.scope = Scope::Aws {
            account: account.to_string(),
            region: region.to_string(),
        };
        ctx
    }

    /// The template, parameters and capabilities of `set` with an instance's overrides.
    fn instance_input(set: &Value, overrides: &Value) -> Value {
        let mut parameters: Map<String, Value> = list(&set["parameters"])
            .map(|p| (text(&p["ParameterKey"]), p.clone()))
            .collect();
        for p in list(overrides) {
            parameters.insert(text(&p["ParameterKey"]), p.clone());
        }
        json!({
            "TemplateBody": set["body"],
            "Parameters": parameters.into_values().collect::<Vec<_>>(),
            "Capabilities": set["capabilities"],
            "Tags": set["tags"],
        })
    }

    /// Creates or updates the stack of one instance. Returns what was started, or `None` when
    /// the stack already matches.
    async fn deploy(
        &self,
        set: &Value,
        instance: &Value,
    ) -> Result<Option<(String, &'static str)>, CloudError> {
        let (account, region) = (text(&instance["account"]), text(&instance["region"]));
        let ctx = self.there(&account, &region);
        let input = OpInput {
            body: Self::instance_input(set, &instance["overrides"]),
            ..Default::default()
        };
        let mut request = Request::new(self.host, self.engine, &ctx, input);
        request.depth = self.depth;
        let mut submission = request.submission(None).await?;
        let role = set["execRole"].as_str().unwrap_or(EXEC_ROLE);
        submission.principal = request.passed_role(&format!("arn:aws:iam::{account}:role/{role}"));
        let existing = self
            .stack_of(&instance["stackId"])
            .filter(|s| s.status != StackStatus::DeleteComplete);
        let Some(stack) = existing else {
            let name = format!(
                "StackSet-{}-{}",
                set["name"].as_str().unwrap_or_default(),
                self.host.ids.uuid()
            );
            let new = request.new_stack(&name, submission)?;
            let made = self
                .engine
                .create(&self.ctx.sandbox, new, OnFailure::Delete)
                .map_err(api::stack_error)?;
            return Ok(Some((made.id, "CREATE")));
        };
        let settled = matches!(
            stack.status,
            StackStatus::CreateComplete | StackStatus::UpdateComplete
        );
        if settled && request.unchanged(&stack, &submission)? {
            return Ok(None);
        }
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
                    on_failure: OnFailure::Rollback,
                },
            )
            .map_err(api::stack_error)?;
        Ok(Some((updated.id, "UPDATE")))
    }

    /// Deploys `wanted` instances and records the operation.
    async fn deploy_operation(
        &self,
        mut set: Value,
        action: &str,
        wanted: Vec<Value>,
        regions: usize,
    ) -> Result<Value, CloudError> {
        let id = self.new_operation(&set)?;
        let per_region = wanted.len().div_ceil(regions.max(1));
        let allowed = tolerance(&self.body, per_region)?;
        let mut results = Vec::new();
        let mut instances: Vec<Value> = set["instances"].as_array().cloned().unwrap_or_default();
        for mut instance in wanted {
            let (account, region) = (text(&instance["account"]), text(&instance["region"]));
            let mut result = json!({"account": account, "region": region});
            match self.deploy(&set, &instance).await {
                Ok(Some((stack, kind))) => {
                    instance["stackId"] = json!(stack);
                    instance["status"] = json!("OUTDATED");
                    instance["detailed"] = json!("RUNNING");
                    instance["reason"] = Value::Null;
                    result["stackId"] = json!(stack);
                    result["kind"] = json!(kind);
                    result["status"] = json!("RUNNING");
                }
                Ok(None) => {
                    instance["status"] = json!("CURRENT");
                    instance["detailed"] = json!("SUCCEEDED");
                    instance["reason"] = Value::Null;
                    result["status"] = json!("SUCCEEDED");
                }
                Err(e) => {
                    instance["status"] = json!("OUTDATED");
                    instance["detailed"] = json!("FAILED");
                    instance["reason"] = json!(e.message);
                    result["status"] = json!("FAILED");
                    result["reason"] = json!(e.message);
                }
            }
            match instances
                .iter_mut()
                .find(|i| matches_instance(i, &account, &region))
            {
                Some(i) => *i = instance,
                None => instances.push(instance),
            }
            results.push(result);
        }
        set["instances"] = json!(instances);
        self.record_operation(set, &id, action, results, allowed)
    }

    fn record_operation(
        &self,
        mut set: Value,
        id: &str,
        action: &str,
        results: Vec<Value>,
        allowed: usize,
    ) -> Result<Value, CloudError> {
        let mut operations = set["operations"].as_array().cloned().unwrap_or_default();
        operations.push(json!({
            "id": id, "action": action, "status": "RUNNING", "created": self.now(),
            "tolerance": allowed, "results": results,
            "retain": types::boolean(&self.body["RetainStacks"]),
            "preferences": self.body["OperationPreferences"],
        }));
        set["operations"] = json!(operations);
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        self.settle(&mut set);
        self.save_set(&set)?;
        Ok(json!({ "OperationId": id }))
    }

    pub async fn create_stack_set(&self) -> Result<Value, CloudError> {
        self_managed(&self.body)?;
        api::accept(
            &self.body,
            &[
                "StackSetName",
                "Description",
                "TemplateBody",
                "TemplateURL",
                "Parameters",
                "Capabilities",
                "Tags",
                "AdministrationRoleARN",
                "ExecutionRoleName",
                "PermissionModel",
                "ManagedExecution",
                "CallAs",
                "ClientRequestToken",
            ],
        )?;
        let name = required(&self.body, "StackSetName")?;
        let valid = name.len() <= 128
            && name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !valid {
            return Err(invalid(format!("Invalid StackSet name: {name}")));
        }
        let submission = self.submission(None).await?;
        let (account, region) = account_region(self.ctx);
        let admin = str_of(&self.body, "AdministrationRoleARN")
            .map(str::to_string)
            .unwrap_or_else(|| format!("arn:aws:iam::{account}:role/{ADMIN_ROLE}"));
        let id = format!("{name}:{}", self.host.ids.uuid());
        let set = json!({
            "name": name, "id": id, "status": "ACTIVE",
            "arn": format!("arn:aws:cloudformation:{region}:{account}:stackset/{id}"),
            "body": submission.source["body"],
            "parameters": submission.extra["Parameters"],
            "capabilities": submission.extra["Capabilities"],
            "tags": submission.extra["Tags"],
            "description": str_of(&self.body, "Description"),
            "templateDescription": submission.extra["Description"],
            "adminRole": admin,
            "execRole": str_of(&self.body, "ExecutionRoleName").unwrap_or(EXEC_ROLE),
            "instances": [], "operations": [],
        });
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        if self
            .all_sets()
            .iter()
            .any(|s| s["status"] == "ACTIVE" && s["name"] == name)
        {
            return Err(coded(
                "NameAlreadyExistsException",
                format!("StackSet {name} already exists"),
                409,
            ));
        }
        self.save_set(&set)?;
        Ok(json!({ "StackSetId": id }))
    }

    pub async fn update_stack_set(&self) -> Result<Value, CloudError> {
        self_managed(&self.body)?;
        api::accept(
            &self.body,
            &[
                "StackSetName",
                "Description",
                "TemplateBody",
                "TemplateURL",
                "UsePreviousTemplate",
                "Parameters",
                "Capabilities",
                "Tags",
                "OperationPreferences",
                "AdministrationRoleARN",
                "ExecutionRoleName",
                "PermissionModel",
                "ManagedExecution",
                "CallAs",
                "OperationId",
                "Accounts",
                "Regions",
            ],
        )?;
        let mut set = self.locked_set()?;
        self.new_operation(&set)?;
        // The previous template, parameters and tags, unless the request gives new ones.
        let previous = Stack {
            source: json!({"body": set["body"]}),
            extra: json!({"Parameters": set["parameters"], "Capabilities": set["capabilities"],
                          "Tags": set["tags"]}),
            ..Default::default()
        };
        let submission = self.submission(Some(&previous)).await?;
        set["body"] = submission.source["body"].clone();
        set["parameters"] = submission.extra["Parameters"].clone();
        set["capabilities"] = submission.extra["Capabilities"].clone();
        set["tags"] = submission.extra["Tags"].clone();
        set["templateDescription"] = submission.extra["Description"].clone();
        for (arg, key) in [
            ("Description", "description"),
            ("AdministrationRoleARN", "adminRole"),
            ("ExecutionRoleName", "execRole"),
        ] {
            if let Some(v) = str_of(&self.body, arg) {
                set[key] = json!(v);
            }
        }
        let all: Vec<Value> = list(&set["instances"]).cloned().collect();
        let only = if self.body["Accounts"].is_null() && self.body["Regions"].is_null() {
            None
        } else {
            Some(targets(&self.body)?)
        };
        let chosen = |i: &Value| {
            only.as_ref().is_none_or(|(accounts, regions)| {
                accounts.contains(&text(&i["account"])) && regions.contains(&text(&i["region"]))
            })
        };
        let mut instances = all.clone();
        for i in instances.iter_mut().filter(|i| !chosen(i)) {
            i["status"] = json!("OUTDATED");
        }
        set["instances"] = json!(instances);
        let wanted: Vec<Value> = all.into_iter().filter(chosen).collect();
        let regions = wanted
            .iter()
            .map(|i| text(&i["region"]))
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        self.deploy_operation(set, "UPDATE", wanted, regions).await
    }

    fn locked_set(&self) -> Result<Value, CloudError> {
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        self.set()
    }

    /// CreateStackInstances, and UpdateStackInstances when `update`.
    pub async fn stack_instances(&self, update: bool) -> Result<Value, CloudError> {
        self_managed(&self.body)?;
        api::accept(
            &self.body,
            &[
                "StackSetName",
                "Accounts",
                "Regions",
                "ParameterOverrides",
                "OperationPreferences",
                "OperationId",
                "CallAs",
            ],
        )?;
        let (accounts, regions) = targets(&self.body)?;
        let set = self.locked_set()?;
        let overrides: Option<Vec<Value>> = match &self.body["ParameterOverrides"] {
            Value::Null => None,
            v => Some(
                list(v)
                    .filter(|p| !types::boolean(&p["UsePreviousValue"]))
                    .map(|p| {
                        json!({"ParameterKey": p["ParameterKey"], "ParameterValue": p["ParameterValue"]})
                    })
                    .collect(),
            ),
        };
        let mut wanted = Vec::new();
        for account in &accounts {
            for region in &regions {
                let existing = list(&set["instances"])
                    .find(|i| matches_instance(i, account, region))
                    .cloned();
                if update && existing.is_none() {
                    return Err(coded(
                        "StackInstanceNotFoundException",
                        format!("No stack instance for account {account} in {region}"),
                        404,
                    ));
                }
                let mut instance = existing.unwrap_or_else(
                    || json!({"account": account, "region": region, "overrides": []}),
                );
                if let Some(o) = &overrides {
                    // A value kept with UsePreviousValue stays as the instance had it.
                    let kept = list(&self.body["ParameterOverrides"])
                        .filter(|p| types::boolean(&p["UsePreviousValue"]))
                        .filter_map(|p| {
                            list(&instance["overrides"])
                                .find(|q| q["ParameterKey"] == p["ParameterKey"])
                                .cloned()
                        })
                        .collect::<Vec<_>>();
                    instance["overrides"] =
                        json!(o.iter().cloned().chain(kept).collect::<Vec<_>>());
                }
                wanted.push(instance);
            }
        }
        let action = if update { "UPDATE" } else { "CREATE" };
        self.deploy_operation(set, action, wanted, regions.len())
            .await
    }

    pub async fn delete_stack_instances(&self) -> Result<Value, CloudError> {
        self_managed(&self.body)?;
        api::accept(
            &self.body,
            &[
                "StackSetName",
                "Accounts",
                "Regions",
                "RetainStacks",
                "OperationPreferences",
                "OperationId",
                "CallAs",
            ],
        )?;
        let (accounts, regions) = targets(&self.body)?;
        if self.body["RetainStacks"].is_null() {
            return Err(invalid("RetainStacks is required"));
        }
        let retain = types::boolean(&self.body["RetainStacks"]);
        let mut set = self.locked_set()?;
        let id = self.new_operation(&set)?;
        let allowed = tolerance(&self.body, accounts.len())?;
        let mut instances: Vec<Value> = set["instances"].as_array().cloned().unwrap_or_default();
        let mut results = Vec::new();
        for account in &accounts {
            for region in &regions {
                let mut result =
                    json!({"account": account, "region": region, "status": "SUCCEEDED"});
                let at = instances
                    .iter()
                    .position(|i| matches_instance(i, account, region));
                let Some(at) = at else {
                    result["status"] = json!("FAILED");
                    result["reason"] = json!("There is no stack instance to delete");
                    results.push(result);
                    continue;
                };
                let stack = self
                    .stack_of(&instances[at]["stackId"])
                    .filter(|s| s.status != StackStatus::DeleteComplete);
                match stack.filter(|_| !retain) {
                    None => {
                        instances.remove(at);
                    }
                    Some(stack) => {
                        let role = set["execRole"].as_str().unwrap_or(EXEC_ROLE);
                        let ctx = self.there(account, region);
                        let request =
                            Request::new(self.host, self.engine, &ctx, OpInput::default());
                        let principal =
                            request.passed_role(&format!("arn:aws:iam::{account}:role/{role}"));
                        match self.engine.delete(
                            &self.ctx.sandbox,
                            &stack.id,
                            principal,
                            self.depth,
                            Vec::new(),
                        ) {
                            Ok(_) => {
                                instances[at]["detailed"] = json!("RUNNING");
                                result["status"] = json!("RUNNING");
                                result["kind"] = json!("DELETE");
                                result["stackId"] = json!(stack.id);
                            }
                            Err(e) => {
                                result["status"] = json!("FAILED");
                                result["reason"] = json!(e.message);
                            }
                        }
                    }
                }
                results.push(result);
            }
        }
        set["instances"] = json!(instances);
        self.record_operation(set, &id, "DELETE", results, allowed)
    }

    pub fn delete_stack_set(&self) -> Result<Value, CloudError> {
        self_managed(&self.body)?;
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let mut set = self.set()?;
        if list(&set["operations"]).any(|o| o["status"] == "RUNNING") {
            return Err(coded(
                "OperationInProgressException",
                "Another Operation on the StackSet is in progress",
                409,
            ));
        }
        if list(&set["instances"]).next().is_some() {
            return Err(coded(
                "StackSetNotEmptyException",
                "StackSet is not empty",
                409,
            ));
        }
        set["status"] = json!("DELETED");
        self.save_set(&set)?;
        Ok(json!({}))
    }

    pub fn describe_stack_set(&self) -> Result<Value, CloudError> {
        let set = self.locked_set()?;
        let regions: std::collections::BTreeSet<String> = list(&set["instances"])
            .map(|i| text(&i["region"]))
            .collect();
        let mut out = json!({
            "StackSetName": set["name"], "StackSetId": set["id"], "StackSetARN": set["arn"],
            "Status": set["status"], "TemplateBody": set["body"],
            "Parameters": set["parameters"], "Capabilities": set["capabilities"],
            "Tags": set["tags"], "AdministrationRoleARN": set["adminRole"],
            "ExecutionRoleName": set["execRole"], "PermissionModel": "SELF_MANAGED",
            "ManagedExecution": {"Active": false}, "Regions": regions,
        });
        if !set["description"].is_null() {
            out["Description"] = set["description"].clone();
        }
        Ok(json!({ "StackSet": out }))
    }

    pub fn list_stack_sets(&self) -> Result<Value, CloudError> {
        let wanted = str_of(&self.body, "Status");
        let sets: Vec<Value> = self
            .all_sets()
            .into_iter()
            .filter(|s| wanted.is_none_or(|w| s["status"] == w))
            .map(|s| {
                let mut out = json!({
                    "StackSetName": s["name"], "StackSetId": s["id"], "Status": s["status"],
                    "PermissionModel": "SELF_MANAGED", "DriftStatus": "NOT_CHECKED",
                    "ManagedExecution": {"Active": false},
                });
                if !s["description"].is_null() {
                    out["Description"] = s["description"].clone();
                }
                out
            })
            .collect();
        Ok(page(sets, &self.body, "Summaries"))
    }

    pub fn list_stack_instances(&self) -> Result<Value, CloudError> {
        let set = self.locked_set()?;
        if list(&self.body["Filters"]).next().is_some() {
            return Err(invalid("MCLE does not support the parameter Filters"));
        }
        let account = str_of(&self.body, "StackInstanceAccount");
        let region = str_of(&self.body, "StackInstanceRegion");
        let found: Vec<Value> = list(&set["instances"])
            .filter(|i| account.is_none_or(|a| i["account"] == a))
            .filter(|i| region.is_none_or(|r| i["region"] == r))
            .map(|i| {
                let mut v = instance_view(&set, i);
                if let Some(o) = v.as_object_mut() {
                    o.remove("ParameterOverrides");
                }
                v
            })
            .collect();
        Ok(page(found, &self.body, "Summaries"))
    }

    pub fn describe_stack_instance(&self) -> Result<Value, CloudError> {
        let set = self.locked_set()?;
        let account = required(&self.body, "StackInstanceAccount")?;
        let region = required(&self.body, "StackInstanceRegion")?;
        let instance = list(&set["instances"])
            .find(|i| matches_instance(i, account, region))
            .ok_or_else(|| {
                coded(
                    "StackInstanceNotFoundException",
                    format!("No stack instance for account {account} in {region}"),
                    404,
                )
            })?;
        Ok(json!({ "StackInstance": instance_view(&set, instance) }))
    }

    fn operation_view(op: &Value) -> Value {
        let mut out = json!({
            "OperationId": op["id"], "Action": op["action"], "Status": op["status"],
            "CreationTimestamp": op["created"],
        });
        if !op["ended"].is_null() {
            out["EndTimestamp"] = op["ended"].clone();
        }
        out
    }

    fn operation(&self, set: &Value) -> Result<Value, CloudError> {
        let id = required(&self.body, "OperationId")?;
        list(&set["operations"])
            .find(|o| o["id"] == id)
            .cloned()
            .ok_or_else(|| {
                coded(
                    "OperationNotFoundException",
                    format!("Operation {id} does not exist"),
                    404,
                )
            })
    }

    pub fn describe_stack_set_operation(&self) -> Result<Value, CloudError> {
        let set = self.locked_set()?;
        let op = self.operation(&set)?;
        let mut out = Self::operation_view(&op);
        out["StackSetId"] = set["id"].clone();
        out["AdministrationRoleARN"] = set["adminRole"].clone();
        out["ExecutionRoleName"] = set["execRole"].clone();
        if op["action"] == "DELETE" {
            out["RetainStacks"] = op["retain"].clone();
        }
        if !op["preferences"].is_null() {
            out["OperationPreferences"] = op["preferences"].clone();
        }
        Ok(json!({ "StackSetOperation": out }))
    }

    pub fn list_stack_set_operations(&self) -> Result<Value, CloudError> {
        let set = self.locked_set()?;
        let mut all: Vec<Value> = list(&set["operations"]).map(Self::operation_view).collect();
        all.reverse();
        Ok(page(all, &self.body, "Summaries"))
    }

    pub fn list_stack_set_operation_results(&self) -> Result<Value, CloudError> {
        let set = self.locked_set()?;
        let op = self.operation(&set)?;
        let results = list(&op["results"])
            .map(|r| {
                let mut out = json!({
                    "Account": r["account"], "Region": r["region"], "Status": r["status"],
                });
                if !r["reason"].is_null() {
                    out["StatusReason"] = r["reason"].clone();
                }
                out
            })
            .collect();
        Ok(page(results, &self.body, "Summaries"))
    }
}
