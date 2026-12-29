#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// Web ACLs, IP sets, regex pattern sets and rule groups, with WAF's optimistic locking
/// (every change needs the current `LockToken` and returns the next one), tags, web ACL
/// associations and logging configurations.
pub struct Wafv2 {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Wafv2 {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

/// Operation suffix, record type, list member, ARN segment.
const KINDS: [(&str, &str, &str, &str); 4] = [
    ("WebACL", "webacl", "WebACLs", "webacl"),
    ("IPSet", "ipset", "IPSets", "ipset"),
    (
        "RegexPatternSet",
        "regexpatternset",
        "RegexPatternSets",
        "regexpatternset",
    ),
    ("RuleGroup", "rulegroup", "RuleGroups", "rulegroup"),
];
const TAGS: &str = "tags";
const MANAGED_GROUPS: [&str; 10] = [
    "AWSManagedRulesCommonRuleSet",
    "AWSManagedRulesAdminProtectionRuleSet",
    "AWSManagedRulesKnownBadInputsRuleSet",
    "AWSManagedRulesSQLiRuleSet",
    "AWSManagedRulesLinuxRuleSet",
    "AWSManagedRulesUnixRuleSet",
    "AWSManagedRulesWindowsRuleSet",
    "AWSManagedRulesPHPRuleSet",
    "AWSManagedRulesWordPressRuleSet",
    "AWSManagedRulesAmazonIpReputationList",
];
const ASSOCIATION: &str = "association";
const LOGGING: &str = "logging";
/// Request members that identify an entity or carry protocol state rather than its content.
const CONTROL: [&str; 5] = ["Name", "Scope", "Id", "LockToken", "Tags"];

fn err(code: &str, msg: impl Into<String>) -> CloudError {
    let kind = match code {
        "WAFNonexistentItemException" => ErrorKind::NotFound,
        "WAFDuplicateItemException" => ErrorKind::AlreadyExists,
        "WAFOptimisticLockException" => ErrorKind::Conflict,
        _ => ErrorKind::InvalidArgument,
    };
    CloudError::new(kind, msg).with_code(code).with_status(400)
}

fn missing() -> CloudError {
    err(
        "WAFNonexistentItemException",
        "AWS WAF couldn’t perform the operation because your resource doesn’t exist.",
    )
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn account_region(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

impl Wafv2 {
    fn parent(ctx: &RequestContext, scope: &str) -> Result<String, CloudError> {
        let (account, region) = account_region(ctx);
        match scope {
            "REGIONAL" => Ok(format!("{account}/{region}/regional")),
            "CLOUDFRONT" => Ok(format!("{account}/global")),
            _ => Err(err(
                "WAFInvalidParameterException",
                "Error reason: The scope is not valid., field: SCOPE_VALUE, parameter: Scope",
            )),
        }
    }

    fn arn(ctx: &RequestContext, scope: &str, segment: &str, name: &str, id: &str) -> String {
        let (account, region) = account_region(ctx);
        let (region, kind) = if scope == "CLOUDFRONT" {
            ("us-east-1".to_string(), "global")
        } else {
            (region, "regional")
        };
        format!("arn:aws:wafv2:{region}:{account}:{kind}/{segment}/{name}/{id}")
    }

    fn find(
        &self,
        ctx: &RequestContext,
        ty: &str,
        input: &Value,
    ) -> Result<CrudRecord, CloudError> {
        let parent = Self::parent(ctx, str_of(input, "Scope"))?;
        let rec = self
            .engine
            .get(
                &ctx.sandbox,
                ty,
                &format!("{parent}/{}", str_of(input, "Id")),
            )
            .ok_or_else(missing)?;
        if !input.get("Name").is_none_or(|n| *n == rec.body["Name"]) {
            return Err(missing());
        }
        Ok(rec)
    }

    fn by_arn(&self, ctx: &RequestContext, arn: &str) -> Option<CrudRecord> {
        KINDS.iter().find_map(|(_, ty, _, _)| {
            self.engine
                .list(&ctx.sandbox, ty, "")
                .into_iter()
                .find(|r| r.body["ARN"] == arn)
        })
    }

    fn lock_token(&self) -> String {
        self.host.ids.uuid().to_string()
    }

    fn check_lock(rec: &CrudRecord, input: &Value) -> Result<(), CloudError> {
        if input.get("LockToken") != rec.body.get("LockToken") {
            return Err(err(
                "WAFOptimisticLockException",
                "AWS WAF couldn’t save your changes because someone changed the resource after you started to edit it. Reapply your changes.",
            ));
        }
        Ok(())
    }

    fn summary(rec: &CrudRecord) -> Value {
        let b = &rec.body;
        let mut s = json!({
            "Name": b["Name"], "Id": b["Id"], "LockToken": b["LockToken"], "ARN": b["ARN"],
        });
        if let Some(d) = b.get("Description") {
            s["Description"] = d.clone();
        }
        s
    }

    /// The entity as `Get<Kind>` returns it: content plus identity, without request-only members.
    fn view(rec: &CrudRecord) -> Value {
        let mut v = rec.body.clone();
        if let Some(o) = v.as_object_mut() {
            o.remove("LockToken");
            o.remove("Scope");
            o.retain(|k, _| !k.starts_with('_'));
        }
        v
    }

    fn create(
        &self,
        ctx: &RequestContext,
        kind: (&str, &str, &str, &str),
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let (op_kind, ty, _, segment) = kind;
        let scope = str_of(input, "Scope");
        let name = str_of(input, "Name");
        let parent = Self::parent(ctx, scope)?;
        if name.is_empty() {
            return Err(err(
                "WAFInvalidParameterException",
                "Error reason: The name is not valid., field: NAME, parameter: Name",
            ));
        }
        if self
            .engine
            .list(&ctx.sandbox, ty, &parent)
            .iter()
            .any(|r| r.parent == parent && r.body["Name"] == name)
        {
            return Err(err(
                "WAFDuplicateItemException",
                "AWS WAF couldn’t perform the operation because some resource in your request is a duplicate of an existing one.",
            ));
        }
        let id = self.host.ids.uuid().to_string();
        let arn = Self::arn(ctx, scope, segment, name, &id);
        let mut body: Map<String, Value> = input.as_object().cloned().unwrap_or_default();
        body.remove("Tags");
        body.insert("Id".into(), json!(id));
        body.insert("ARN".into(), json!(arn));
        body.insert("LockToken".into(), json!(self.lock_token()));
        let (account, _) = account_region(ctx);
        match op_kind {
            "WebACL" => {
                body.entry("Rules").or_insert(json!([]));
                body.insert("Capacity".into(), json!(capacity(&body["Rules"])));
                body.insert("ManagedByFirewallManager".into(), json!(false));
                body.insert(
                    "LabelNamespace".into(),
                    json!(format!("awswaf:{account}:webacl:{name}:")),
                );
            }
            "RuleGroup" => {
                body.entry("Rules").or_insert(json!([]));
                body.insert(
                    "LabelNamespace".into(),
                    json!(format!("awswaf:{account}:rulegroup:{name}:")),
                );
            }
            "IPSet" => {
                body.entry("Addresses").or_insert(json!([]));
            }
            _ => {}
        }
        let t = CrudTarget {
            id: format!("{parent}/{id}"),
            name: name.to_string(),
            parent,
        };
        let rec = self
            .engine
            .create(&ctx.sandbox, ty, &t, Value::Object(body))?
            .ok_or_else(|| err("WAFDuplicateItemException", "duplicate"))?;
        self.set_tags(ctx, &arn, input.get("Tags"), &[])?;
        Ok(OpOutput::json(json!({ "Summary": Self::summary(&rec) })))
    }

    fn update(
        &self,
        ctx: &RequestContext,
        kind: (&str, &str, &str, &str),
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.find(ctx, kind.1, input)?;
        Self::check_lock(&rec, input)?;
        let mut body = rec.body.clone();
        let o = body
            .as_object_mut()
            .ok_or_else(|| CloudError::internal("record is not an object"))?;
        // Update replaces the entity's content: optional members left out are cleared.
        let keep = [
            "Name",
            "Scope",
            "Id",
            "ARN",
            "LockToken",
            "LabelNamespace",
            "ManagedByFirewallManager",
            "IPAddressVersion",
            "Capacity",
        ];
        o.retain(|k, _| keep.contains(&k.as_str()) || k.starts_with('_'));
        for (k, v) in input.as_object().into_iter().flatten() {
            if !CONTROL.contains(&k.as_str()) {
                o.insert(k.clone(), v.clone());
            }
        }
        if matches!(kind.0, "WebACL" | "RuleGroup") {
            o.entry("Rules").or_insert(json!([]));
        }
        if kind.0 == "WebACL" {
            let c = capacity(o.get("Rules").unwrap_or(&json!([])));
            o.insert("Capacity".into(), json!(c));
        }
        let next = self.lock_token();
        o.insert("LockToken".into(), json!(next));
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(OpOutput::json(json!({ "NextLockToken": next })))
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        kind: (&str, &str, &str, &str),
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.find(ctx, kind.1, input)?;
        Self::check_lock(&rec, input)?;
        let arn = rec.body["ARN"].clone();
        if kind.0 == "WebACL"
            && self
                .engine
                .list(&ctx.sandbox, ASSOCIATION, "")
                .iter()
                .any(|a| a.body["WebACLArn"] == arn)
        {
            return Err(err(
                "WAFAssociatedItemException",
                "AWS WAF couldn’t perform the operation because your resource is being used by another resource or it’s associated with another resource.",
            ));
        }
        self.engine.delete(&ctx.sandbox, kind.1, &rec.id);
        if let Some(a) = arn.as_str() {
            self.engine.delete(&ctx.sandbox, TAGS, a);
            self.engine.delete(&ctx.sandbox, LOGGING, a);
        }
        Ok(OpOutput::json(json!({})))
    }

    fn list(
        &self,
        ctx: &RequestContext,
        kind: (&str, &str, &str, &str),
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let parent = Self::parent(ctx, str_of(input, "Scope"))?;
        let mut items: Vec<CrudRecord> = self
            .engine
            .list(&ctx.sandbox, kind.1, &parent)
            .into_iter()
            .filter(|r| r.parent == parent)
            .collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        let list: Vec<Value> = items.iter().map(Self::summary).collect();
        Ok(OpOutput::json(json!({ kind.2: list })))
    }

    fn get(
        &self,
        ctx: &RequestContext,
        kind: (&str, &str, &str, &str),
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.find(ctx, kind.1, input)?;
        Ok(OpOutput::json(
            json!({ kind.0: Self::view(&rec), "LockToken": rec.body["LockToken"] }),
        ))
    }

    fn tags_of(&self, ctx: &RequestContext, arn: &str) -> Vec<Value> {
        self.engine
            .get(&ctx.sandbox, TAGS, arn)
            .and_then(|r| r.body["TagList"].as_array().cloned())
            .unwrap_or_default()
    }

    fn set_tags(
        &self,
        ctx: &RequestContext,
        arn: &str,
        add: Option<&Value>,
        remove: &[Value],
    ) -> Result<(), CloudError> {
        let mut tags = self.tags_of(ctx, arn);
        for t in add.and_then(Value::as_array).into_iter().flatten() {
            tags.retain(|x| x["Key"] != t["Key"]);
            tags.push(t.clone());
        }
        tags.retain(|x| !remove.contains(&x["Key"]));
        let body = json!({ "TagList": tags });
        match self.engine.get(&ctx.sandbox, TAGS, arn) {
            Some(r) => {
                self.engine.replace(&ctx.sandbox, r, body)?;
            }
            None => {
                let t = CrudTarget {
                    id: arn.to_string(),
                    name: arn.to_string(),
                    parent: String::new(),
                };
                self.engine.create(&ctx.sandbox, TAGS, &t, body)?;
            }
        }
        Ok(())
    }

    fn tagging(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let arn = str_of(input, "ResourceARN");
        if self.by_arn(ctx, arn).is_none() {
            return Err(missing());
        }
        match op {
            "TagResource" => self.set_tags(ctx, arn, input.get("Tags"), &[])?,
            "UntagResource" => {
                let keys = input["TagKeys"].as_array().cloned().unwrap_or_default();
                self.set_tags(ctx, arn, None, &keys)?
            }
            _ => {
                return Ok(OpOutput::json(json!({
                    "TagInfoForResource": { "ResourceARN": arn, "TagList": self.tags_of(ctx, arn) }
                })))
            }
        }
        Ok(OpOutput::json(json!({})))
    }

    fn association(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let resource = str_of(input, "ResourceArn");
        let current = self.engine.get(&ctx.sandbox, ASSOCIATION, resource);
        match op {
            "AssociateWebACL" => {
                let acl = str_of(input, "WebACLArn");
                if self.by_arn(ctx, acl).is_none() {
                    return Err(missing());
                }
                let body = json!({ "WebACLArn": acl, "ResourceArn": resource });
                match current {
                    Some(r) => {
                        self.engine.replace(&ctx.sandbox, r, body)?;
                    }
                    None => {
                        let t = CrudTarget {
                            id: resource.to_string(),
                            name: resource.to_string(),
                            parent: String::new(),
                        };
                        self.engine.create(&ctx.sandbox, ASSOCIATION, &t, body)?;
                    }
                }
                Ok(OpOutput::json(json!({})))
            }
            "DisassociateWebACL" => {
                self.engine.delete(&ctx.sandbox, ASSOCIATION, resource);
                Ok(OpOutput::json(json!({})))
            }
            _ => {
                let acl = current
                    .and_then(|a| self.by_arn(ctx, str_of(&a.body, "WebACLArn")))
                    .map(|r| Self::view(&r));
                Ok(OpOutput::json(match acl {
                    Some(a) => json!({ "WebACL": a }),
                    None => json!({}),
                }))
            }
        }
    }

    fn resources_of(&self, ctx: &RequestContext, input: &Value) -> Result<OpOutput, CloudError> {
        let acl = str_of(input, "WebACLArn");
        if self.by_arn(ctx, acl).is_none() {
            return Err(missing());
        }
        let service = match str_of(input, "ResourceType") {
            "" | "APPLICATION_LOAD_BALANCER" => ":elasticloadbalancing:",
            "API_GATEWAY" => ":apigateway:",
            "APPSYNC" => ":appsync:",
            "COGNITO_USER_POOL" => ":cognito-idp:",
            "APP_RUNNER_SERVICE" => ":apprunner:",
            "VERIFIED_ACCESS_INSTANCE" => ":ec2:",
            _ => ":amplify:",
        };
        let found: Vec<Value> = self
            .engine
            .list(&ctx.sandbox, ASSOCIATION, "")
            .into_iter()
            .filter(|a| str_of(&a.body, "WebACLArn") == acl)
            .map(|a| a.body["ResourceArn"].clone())
            .filter(|a| a.as_str().is_some_and(|a| a.contains(service)))
            .collect();
        Ok(OpOutput::json(json!({ "ResourceArns": found })))
    }

    fn logging_list(&self, ctx: &RequestContext, input: &Value) -> Result<OpOutput, CloudError> {
        let cloudfront = str_of(input, "Scope") == "CLOUDFRONT";
        let (account, region) = match &ctx.scope {
            mcle_sdk::Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => Default::default(),
        };
        let place = match cloudfront {
            true => format!(":us-east-1:{account}:global/"),
            false => format!(":{region}:{account}:regional/"),
        };
        let found: Vec<Value> = self
            .engine
            .list(&ctx.sandbox, LOGGING, "")
            .into_iter()
            .filter(|r| r.name.contains(&place))
            .map(|r| r.body)
            .collect();
        Ok(OpOutput::json(json!({ "LoggingConfigurations": found })))
    }

    fn logging(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        match op {
            "PutLoggingConfiguration" => {
                let cfg = input["LoggingConfiguration"].clone();
                let arn = str_of(&cfg, "ResourceArn").to_string();
                if self.by_arn(ctx, &arn).is_none() {
                    return Err(missing());
                }
                let mut stored = cfg.clone();
                if let Some(o) = stored.as_object_mut() {
                    o.entry("ManagedByFirewallManager").or_insert(json!(false));
                    o.entry("LogType").or_insert(json!("WAF_LOGS"));
                    o.entry("LogScope").or_insert(json!("CUSTOMER"));
                }
                self.engine.delete(&ctx.sandbox, LOGGING, &arn);
                let t = CrudTarget {
                    id: arn.clone(),
                    name: arn,
                    parent: String::new(),
                };
                self.engine
                    .create(&ctx.sandbox, LOGGING, &t, stored.clone())?;
                Ok(OpOutput::json(json!({ "LoggingConfiguration": stored })))
            }
            "GetLoggingConfiguration" => {
                let rec = self
                    .engine
                    .get(&ctx.sandbox, LOGGING, str_of(input, "ResourceArn"))
                    .ok_or_else(missing)?;
                Ok(OpOutput::json(json!({ "LoggingConfiguration": rec.body })))
            }
            _ => {
                self.engine
                    .delete(&ctx.sandbox, LOGGING, str_of(input, "ResourceArn"))
                    .ok_or_else(missing)?;
                Ok(OpOutput::json(json!({})))
            }
        }
    }
}

/// Web ACL capacity units: a fixed estimate per rule, as WAF charges at least one per rule.
fn capacity(rules: &Value) -> u64 {
    rules.as_array().map_or(0, |r| r.len() as u64)
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Wafv2 {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let name = meta.name;
        let body = &input.body;
        match name {
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                return self.tagging(ctx, name, body)
            }
            "AssociateWebACL" | "DisassociateWebACL" | "GetWebACLForResource" => {
                return self.association(ctx, name, body)
            }
            "PutLoggingConfiguration"
            | "GetLoggingConfiguration"
            | "DeleteLoggingConfiguration" => return self.logging(ctx, name, body),
            "ListResourcesForWebACL" => return self.resources_of(ctx, body),
            "ListLoggingConfigurations" => return self.logging_list(ctx, body),
            "ListAvailableManagedRuleGroups" => {
                let groups: Vec<Value> = MANAGED_GROUPS
                    .iter()
                    .map(|n| json!({"VendorName": "AWS", "Name": n, "VersioningSupported": true}))
                    .collect();
                return Ok(OpOutput::json(json!({ "ManagedRuleGroups": groups })));
            }
            "CheckCapacity" => {
                return Ok(OpOutput::json(
                    json!({ "Capacity": capacity(&body["Rules"]) }),
                ))
            }
            _ => {}
        }
        for kind in KINDS {
            let suffix = kind.0;
            if name == format!("Create{suffix}") {
                return self.create(ctx, kind, body);
            }
            if name == format!("Get{suffix}") {
                return self.get(ctx, kind, body);
            }
            if name == format!("Update{suffix}") {
                return self.update(ctx, kind, body);
            }
            if name == format!("Delete{suffix}") {
                return self.delete(ctx, kind, body);
            }
            if name == format!("List{}", kind.2) {
                return self.list(ctx, kind, body);
            }
        }
        Err(CloudError::not_implemented("wafv2", name))
    }
}
