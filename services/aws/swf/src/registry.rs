//! Domains, workflow and activity types, and tags.

use crate::state::{Domain, Type};
use crate::util::{
    check_name, duration, epoch, fault, invalid, name, object, opt, page, text, unknown, R,
};
use crate::{scope, Swf};
use mcle_sdk::RequestContext;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub fn tags_of(tags: &Value) -> R<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let list = match tags {
        Value::Null => return Ok(out),
        Value::Array(a) => a,
        _ => return Err(invalid("tags must be a list")),
    };
    for t in list {
        let key = text(t, "key", 128)?;
        let value = opt(t, "value", 256)?.unwrap_or_default();
        out.insert(key.to_string(), value.to_string());
    }
    Ok(out)
}

const WORKFLOW_DEFAULTS: [&str; 6] = [
    "TaskStartToCloseTimeout",
    "ExecutionStartToCloseTimeout",
    "TaskList",
    "TaskPriority",
    "ChildPolicy",
    "LambdaRole",
];
const ACTIVITY_DEFAULTS: [&str; 6] = [
    "TaskStartToCloseTimeout",
    "TaskHeartbeatTimeout",
    "TaskList",
    "TaskPriority",
    "TaskScheduleToStartTimeout",
    "TaskScheduleToCloseTimeout",
];

fn unknown_domain(name: &str) -> mcle_sdk::CloudError {
    unknown(format!("Unknown domain: {name}"))
}

impl Swf {
    pub(crate) fn key(ctx: &RequestContext, domain: &str) -> String {
        let (account, region) = scope(ctx);
        format!("{account}/{region}/{domain}")
    }

    pub(crate) fn domain(&self, ctx: &RequestContext, body: &Value, member: &str) -> R<Domain> {
        let n = name(body, member)?;
        self.stores
            .domains
            .get(&ctx.sandbox, &Self::key(ctx, n))
            .ok_or_else(|| unknown_domain(n))
    }

    fn save_domain(&self, ctx: &RequestContext, d: &Domain) -> R<()> {
        self.stores
            .domains
            .put(&ctx.sandbox, &Self::key(ctx, &d.name), d)
    }

    pub(crate) fn register_domain(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let n = name(body, "name")?;
        let retention = text(body, "workflowExecutionRetentionPeriodInDays", 8)?;
        if retention != "NONE" && !retention.parse::<u32>().is_ok_and(|d| d <= 90) {
            return Err(invalid(
                "workflowExecutionRetentionPeriodInDays must be 0 to 90 or NONE",
            ));
        }
        let tags = tags_of(&body["tags"])?;
        if tags.len() > 50 {
            return Err(fault(
                "TooManyTagsFault",
                "a domain can have at most 50 tags",
            ));
        }
        let (account, region) = scope(ctx);
        let d = Domain {
            name: n.to_string(),
            arn: format!("arn:aws:swf:{region}:{account}:/domain/{n}"),
            description: opt(body, "description", 1024)?.map(str::to_string),
            deprecated: false,
            retention: retention.to_string(),
            tags,
        };
        if !self
            .stores
            .domains
            .insert_new(&ctx.sandbox, &Self::key(ctx, n), &d)?
        {
            return Err(fault("DomainAlreadyExistsFault", n.to_string()));
        }
        Ok(Value::Null)
    }

    fn domain_info(d: &Domain) -> Value {
        object([
            ("name", json!(d.name)),
            (
                "status",
                json!(if d.deprecated {
                    "DEPRECATED"
                } else {
                    "REGISTERED"
                }),
            ),
            ("description", json!(d.description)),
            ("arn", json!(d.arn)),
        ])
    }

    pub(crate) fn describe_domain(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let d = self.domain(ctx, body, "name")?;
        Ok(json!({
            "domainInfo": Self::domain_info(&d),
            "configuration": { "workflowExecutionRetentionPeriodInDays": d.retention },
        }))
    }

    pub(crate) fn list_domains(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let deprecated = status(body)?;
        let mut all: Vec<Domain> = self
            .stores
            .domains
            .list(&ctx.sandbox, &Self::key(ctx, ""))
            .into_iter()
            .map(|(_, d)| d)
            .filter(|d| d.deprecated == deprecated)
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        if body["reverseOrder"] == true {
            all.reverse();
        }
        page(
            body,
            "domainInfos",
            all.iter().map(Self::domain_info).collect(),
        )
    }

    pub(crate) fn set_domain_deprecated(
        &self,
        ctx: &RequestContext,
        body: &Value,
        deprecated: bool,
    ) -> R<Value> {
        let mut d = self.domain(ctx, body, "name")?;
        if d.deprecated == deprecated {
            let code = if deprecated {
                "DomainDeprecatedFault"
            } else {
                "DomainAlreadyExistsFault"
            };
            return Err(fault(code, d.name));
        }
        d.deprecated = deprecated;
        self.save_domain(ctx, &d)?;
        Ok(Value::Null)
    }

    fn type_key(ctx: &RequestContext, domain: &str, kind: &str, n: &str, v: &str) -> String {
        format!("{}/{kind}/{n}/{v}", Self::key(ctx, domain))
    }

    pub(crate) fn register_type(&self, ctx: &RequestContext, kind: &str, body: &Value) -> R<Value> {
        let domain = self.domain(ctx, body, "domain")?;
        if domain.deprecated {
            return Err(fault("DomainDeprecatedFault", domain.name));
        }
        let (n, version) = (name(body, "name")?, name(body, "version")?);
        if version.chars().count() > 64 {
            return Err(invalid("version is longer than 64 characters"));
        }
        let members: &[&str] = if kind == "workflow" {
            &WORKFLOW_DEFAULTS
        } else {
            &ACTIVITY_DEFAULTS
        };
        let mut defaults = BTreeMap::new();
        for m in members {
            let sent = format!("default{m}");
            let value = &body[&sent];
            if value.is_null() {
                continue;
            }
            match *m {
                "TaskList" => check_name("defaultTaskList", text(value, "name", 256)?)?,
                "TaskPriority" => {
                    if !value.as_str().is_some_and(|p| p.parse::<i32>().is_ok()) {
                        return Err(invalid("defaultTaskPriority must be an integer string"));
                    }
                }
                "ChildPolicy" => {
                    child_policy(value)?;
                }
                "LambdaRole" => {
                    text(body, &sent, 1600)?;
                }
                _ => {
                    duration(body, &sent)?;
                }
            }
            defaults.insert(m.to_string(), value.clone());
        }
        let t = Type {
            name: n.to_string(),
            version: version.to_string(),
            description: opt(body, "description", 1024)?.map(str::to_string),
            deprecated: false,
            created_ms: self.now_ms(),
            deprecated_ms: None,
            defaults,
        };
        if !self.stores.types.insert_new(
            &ctx.sandbox,
            &Self::type_key(ctx, &domain.name, kind, n, version),
            &t,
        )? {
            return Err(fault("TypeAlreadyExistsFault", format!("{n} {version}")));
        }
        Ok(Value::Null)
    }

    /// The domain, key and record of the type a request names.
    fn named_type(
        &self,
        ctx: &RequestContext,
        kind: &str,
        body: &Value,
    ) -> R<(String, String, Type)> {
        let domain = self.domain(ctx, body, "domain")?;
        let member = format!("{kind}Type");
        let (n, v) = (
            name(&body[&member], "name")?,
            name(&body[&member], "version")?,
        );
        let key = Self::type_key(ctx, &domain.name, kind, n, v);
        let t = self
            .stores
            .types
            .get(&ctx.sandbox, &key)
            .ok_or_else(|| unknown(format!("Unknown type: {n} {v}")))?;
        Ok((domain.name, key, t))
    }

    fn type_info(kind: &str, t: &Type) -> Value {
        let mut info = object([
            (
                "status",
                json!(if t.deprecated {
                    "DEPRECATED"
                } else {
                    "REGISTERED"
                }),
            ),
            ("description", json!(t.description)),
            ("creationDate", epoch(t.created_ms)),
            ("deprecationDate", json!(t.deprecated_ms.map(epoch))),
        ]);
        info[format!("{kind}Type")] = json!({ "name": t.name, "version": t.version });
        info
    }

    pub(crate) fn describe_type(&self, ctx: &RequestContext, kind: &str, body: &Value) -> R<Value> {
        let (.., t) = self.named_type(ctx, kind, body)?;
        let mut configuration = serde_json::Map::new();
        for (k, v) in &t.defaults {
            configuration.insert(format!("default{k}"), v.clone());
        }
        Ok(json!({ "typeInfo": Self::type_info(kind, &t), "configuration": configuration }))
    }

    pub(crate) fn list_types(&self, ctx: &RequestContext, kind: &str, body: &Value) -> R<Value> {
        let domain = self.domain(ctx, body, "domain")?;
        let deprecated = status(body)?;
        let wanted = opt(body, "name", 256)?;
        let mut all: Vec<Type> = self
            .stores
            .types
            .list(
                &ctx.sandbox,
                &format!("{}/{kind}/", Self::key(ctx, &domain.name)),
            )
            .into_iter()
            .map(|(_, t)| t)
            .filter(|t| t.deprecated == deprecated && wanted.is_none_or(|w| w == t.name))
            .collect();
        all.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
        if body["reverseOrder"] == true {
            all.reverse();
        }
        let infos = all.iter().map(|t| Self::type_info(kind, t)).collect();
        page(body, "typeInfos", infos)
    }

    pub(crate) fn set_type_deprecated(
        &self,
        ctx: &RequestContext,
        kind: &str,
        body: &Value,
        deprecated: bool,
    ) -> R<Value> {
        let (_, key, mut t) = self.named_type(ctx, kind, body)?;
        if t.deprecated == deprecated {
            let code = if deprecated {
                "TypeDeprecatedFault"
            } else {
                "TypeAlreadyExistsFault"
            };
            return Err(fault(code, format!("{} {}", t.name, t.version)));
        }
        t.deprecated = deprecated;
        t.deprecated_ms = deprecated.then(|| self.now_ms());
        self.stores.types.put(&ctx.sandbox, &key, &t)?;
        Ok(Value::Null)
    }

    pub(crate) fn delete_type(&self, ctx: &RequestContext, kind: &str, body: &Value) -> R<Value> {
        let (_, key, t) = self.named_type(ctx, kind, body)?;
        if !t.deprecated {
            return Err(fault(
                "TypeNotDeprecatedFault",
                format!("{} {}", t.name, t.version),
            ));
        }
        self.stores.types.delete(&ctx.sandbox, &key);
        Ok(Value::Null)
    }

    fn tagged(&self, ctx: &RequestContext, body: &Value) -> R<Domain> {
        let arn = text(body, "resourceArn", 1600)?;
        let n = arn.rsplit_once(":/domain/").map(|(_, n)| n);
        n.and_then(|n| self.stores.domains.get(&ctx.sandbox, &Self::key(ctx, n)))
            .filter(|d| d.arn == arn)
            .ok_or_else(|| unknown(format!("Unknown resource: {arn}")))
    }

    pub(crate) fn tag_op(&self, ctx: &RequestContext, op: &str, body: &Value) -> R<Value> {
        let mut d = self.tagged(ctx, body)?;
        match op {
            "ListTagsForResource" => {
                let tags: Vec<Value> = d
                    .tags
                    .iter()
                    .map(|(k, v)| json!({ "key": k, "value": v }))
                    .collect();
                return Ok(json!({ "tags": tags }));
            }
            "TagResource" => {
                let sent = tags_of(&body["tags"])?;
                if sent.is_empty() {
                    return Err(invalid("tags is required"));
                }
                d.tags.extend(sent);
                if d.tags.len() > 50 {
                    return Err(fault(
                        "TooManyTagsFault",
                        "a domain can have at most 50 tags",
                    ));
                }
            }
            _ => {
                let keys = body["tagKeys"]
                    .as_array()
                    .ok_or_else(|| invalid("tagKeys is required"))?;
                for k in keys.iter().filter_map(Value::as_str) {
                    d.tags.remove(k);
                }
            }
        }
        self.save_domain(ctx, &d)?;
        Ok(Value::Null)
    }
}

fn status(body: &Value) -> R<bool> {
    match body["registrationStatus"].as_str() {
        Some("REGISTERED") => Ok(false),
        Some("DEPRECATED") => Ok(true),
        _ => Err(invalid(
            "registrationStatus must be REGISTERED or DEPRECATED",
        )),
    }
}

pub fn child_policy(v: &Value) -> R<&str> {
    match v.as_str() {
        Some(p @ ("TERMINATE" | "REQUEST_CANCEL" | "ABANDON")) => Ok(p),
        _ => Err(invalid(
            "childPolicy must be TERMINATE, REQUEST_CANCEL or ABANDON",
        )),
    }
}
