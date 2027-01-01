//! IAM policy evaluation for AWS principals (DESIGN.md §9.3, day-1 coverage).
//!
//! Identity-based policies (managed, customer and the built-ins below, and inline policies of
//! the calling IAM role or user, as stored by the `iam` service) and the resource policies of
//! S3 buckets, SQS queues, SNS topics, KMS keys and Secrets Manager secrets, and the trust
//! policies of IAM roles for `sts:AssumeRole`. Explicit deny
//! wins, then any allow, else implicit deny; cross-account access needs the resource policy
//! to allow it too. Supports wildcards, `NotAction`/`NotResource`/`NotPrincipal` and the
//! common string/ARN/bool/numeric condition operators with `IfExists`.
//!
//! Resources are matched as ARNs only (see `arn`). Where MCLE cannot tell which resource a
//! request is about, or what a condition key holds or an operator means, nothing is allowed on
//! the strength of it and a `Deny` that could apply does.

use crate::managed;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::util::glob_match;
use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CloudId, Decision, Host, PolicySet, SandboxId, Scope,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// Where `sts:AssumeRole` puts the MFA serial and code for this evaluator. The IAM layer does not
/// keep `mcle:secret:` context.
const MFA_SERIAL: &str = "mcle:secret:mfa-serial";
const MFA_CODE: &str = "mcle:secret:mfa-code";

pub struct AwsEvaluator {
    crud: CrudEngine,
    host: Host,
}

impl AwsEvaluator {
    pub fn new(host: &Host) -> Self {
        AwsEvaluator {
            crud: CrudEngine::new(host),
            host: host.clone(),
        }
    }
}

/// Policies that cap what the others allow: a permissions boundary or session policies.
struct Limit {
    kind: &'static str,
    docs: Vec<(String, Value)>,
}

fn apply_limits(
    d: Decision,
    limits: &[Limit],
    action: &str,
    resource: Option<&str>,
    ctx: &BTreeMap<String, String>,
) -> Decision {
    let Decision::Allow { mut matched } = d else {
        // A limit's explicit deny stands even where nothing allowed the action.
        let denied =
            limits.iter().find_map(
                |l| match evaluate_documents(&l.docs, action, resource, ctx) {
                    Decision::Deny { reason, matched } if reason == "explicit deny" => {
                        Some(Decision::Deny {
                            reason: format!("explicit deny in a {}", l.kind),
                            matched,
                        })
                    }
                    _ => None,
                },
            );
        return denied.unwrap_or(d);
    };
    for l in limits {
        match evaluate_documents(&l.docs, action, resource, ctx) {
            Decision::Deny { reason, matched } => {
                let reason = if reason == "explicit deny" {
                    format!("explicit deny in a {}", l.kind)
                } else {
                    format!("no {} allows the {action} action", l.kind)
                };
                return Decision::Deny { reason, matched };
            }
            Decision::Allow { matched: m } => matched.extend(m),
        }
    }
    Decision::Allow { matched }
}

/// The document of the AWS managed policy `name`, if MCLE knows it.
pub fn managed_policy(name: &str) -> Option<Value> {
    managed::find(name).map(managed::Managed::document)
}

/// `*` and `?` wildcards.
fn glob(pattern: &str, value: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        glob_match(&pattern.to_lowercase(), &value.to_lowercase())
    } else {
        glob_match(pattern, value)
    }
}

fn strings(v: Option<&Value>) -> Vec<&str> {
    match v {
        Some(Value::String(s)) => vec![s],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    }
}

/// Whether some string matches both globs.
fn overlaps(a: &[u8], b: &[u8]) -> bool {
    // `next[j]` says whether `a[i + 1..]` and `b[j..]` overlap, `row[j]` the same for `a[i..]`.
    let mut next = vec![false; b.len() + 1];
    for i in (0..=a.len()).rev() {
        let mut row = vec![false; b.len() + 1];
        for j in (0..=b.len()).rev() {
            row[j] = match (a.get(i), b.get(j)) {
                (None, None) => true,
                (Some(b'*'), y) => next[j] || (y.is_some() && row[j + 1]),
                (x, Some(b'*')) => row[j + 1] || (x.is_some() && next[j]),
                (Some(&x), Some(&y)) => (x == y || x == b'?' || y == b'?') && next[j + 1],
                _ => false,
            };
        }
        next = row;
    }
    next[0]
}

/// The ARNs a request's resource goes by: a log group is written with and without `:*`.
fn forms(resource: &str) -> Vec<String> {
    let mut out = vec![resource.to_string()];
    if resource.starts_with("arn:aws:logs:")
        && resource.contains(":log-group:")
        && !resource.contains(":log-stream:")
    {
        out.push(match resource.strip_suffix(":*") {
            Some(bare) => bare.to_string(),
            None => format!("{resource}:*"),
        });
    }
    out
}

/// Whether `pattern` matches every resource the request could be about.
fn covers(pattern: &str, resource: Option<&str>) -> bool {
    pattern == "*" || resource.is_some_and(|r| forms(r).iter().any(|f| glob(pattern, f, false)))
}

/// Whether `pattern` matches any resource the request could be about.
fn may_match(pattern: &str, resource: Option<&str>) -> bool {
    pattern == "*"
        || resource.is_some_and(|r| {
            forms(r)
                .iter()
                .any(|f| overlaps(pattern.as_bytes(), f.as_bytes()))
        })
}

/// Condition keys MCLE fills in, so that their absence means the request has none.
fn known_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "aws:principalaccount",
        "aws:principalarn",
        "aws:requestedregion",
        "aws:resourceaccount",
        "aws:multifactorauthage",
        "aws:multifactorauthpresent",
        "iam:passedtoservice",
        "sts:externalid",
        "sts:rolesessionname",
    ]
    .contains(&key.as_str())
        || key.starts_with("aws:principaltag/")
        || key.starts_with("aws:resourcetag/")
        || key.starts_with("s3:buckettag/")
}

/// The values a condition compares with; policies may write numbers and booleans bare.
fn wanted(v: &Value) -> Vec<String> {
    let one = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    match v {
        Value::Array(a) => a.iter().filter_map(one).collect(),
        v => one(v).into_iter().collect(),
    }
}

/// `None` when either side is not a number.
fn numeric(op: &str, actual: &str, want: &[String]) -> Option<bool> {
    let actual: f64 = actual.parse().ok()?;
    let want: Vec<f64> = want.iter().map(|w| w.parse().ok()).collect::<Option<_>>()?;
    let any = |f: &dyn Fn(f64) -> bool| want.iter().any(|&w| f(w));
    Some(match op {
        "NumericEquals" => any(&|w| actual == w),
        "NumericNotEquals" => !any(&|w| actual == w),
        "NumericLessThan" => any(&|w| actual < w),
        "NumericLessThanEquals" => any(&|w| actual <= w),
        "NumericGreaterThan" => any(&|w| actual > w),
        "NumericGreaterThanEquals" => any(&|w| actual >= w),
        _ => return None,
    })
}

/// `None` when MCLE cannot judge the condition.
fn condition_holds(
    op: &str,
    key: &str,
    expected: &Value,
    ctx: &BTreeMap<String, String>,
) -> Option<bool> {
    let (op, if_exists) = match op.strip_suffix("IfExists") {
        Some(o) => (o, true),
        None => (op, false),
    };
    let op = op
        .trim_start_matches("ForAnyValue:")
        .trim_start_matches("ForAllValues:");
    let actual = ctx
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str());
    let want = wanted(expected);
    let Some(actual) = actual else {
        if !known_key(key) {
            return None;
        }
        let null = op == "Null" && want.iter().any(|w| w == "true");
        return Some(if_exists || op.contains("Not") || null);
    };
    if op.starts_with("Numeric") {
        return numeric(op, actual, &want);
    }
    let any = |f: &dyn Fn(&str) -> bool| want.iter().any(|w| f(w));
    Some(match op {
        "StringEquals" | "ArnEquals" => any(&|w| w == actual),
        "StringNotEquals" | "ArnNotEquals" => !any(&|w| w == actual),
        "StringEqualsIgnoreCase" => any(&|w| w.eq_ignore_ascii_case(actual)),
        "StringNotEqualsIgnoreCase" => !any(&|w| w.eq_ignore_ascii_case(actual)),
        "StringLike" | "ArnLike" => any(&|w| glob(w, actual, false)),
        "StringNotLike" | "ArnNotLike" => !any(&|w| glob(w, actual, false)),
        "Bool" => any(&|w| w.eq_ignore_ascii_case(actual)),
        "Null" => any(&|w| w == "false"),
        _ => return None,
    })
}

/// Whether `stmt` applies to the request. A `Deny` applies whenever it might; anything else only
/// when it certainly does.
fn applies(
    stmt: &Value,
    action: &str,
    resource: Option<&str>,
    ctx: &BTreeMap<String, String>,
) -> bool {
    let deny = stmt.get("Effect").and_then(Value::as_str) == Some("Deny");
    let action_ok = match (stmt.get("Action"), stmt.get("NotAction")) {
        (Some(a), _) => strings(Some(a)).iter().any(|p| glob(p, action, true)),
        (None, Some(n)) => !strings(Some(n)).iter().any(|p| glob(p, action, true)),
        _ => false,
    };
    let resource_ok = match (stmt.get("Resource"), stmt.get("NotResource")) {
        (Some(r), _) => strings(Some(r)).iter().any(|p| {
            if deny {
                may_match(p, resource)
            } else {
                covers(p, resource)
            }
        }),
        (None, Some(n)) => !strings(Some(n)).iter().any(|p| {
            if deny {
                covers(p, resource)
            } else {
                may_match(p, resource)
            }
        }),
        _ => false,
    };
    let conditions_ok = stmt
        .get("Condition")
        .and_then(Value::as_object)
        .is_none_or(|ops| {
            ops.iter().all(|(op, keys)| {
                keys.as_object().is_none_or(|k| {
                    k.iter()
                        .all(|(key, v)| condition_holds(op, key, v, ctx).unwrap_or(deny))
                })
            })
        });
    action_ok && resource_ok && conditions_ok
}

/// Evaluates labelled policy documents.
pub fn evaluate_documents(
    docs: &[(String, Value)],
    action: &str,
    resource: Option<&str>,
    ctx: &BTreeMap<String, String>,
) -> Decision {
    let mut allows = Vec::new();
    for (label, doc) in docs {
        let stmts = match doc.get("Statement") {
            Some(Value::Array(a)) => a.clone(),
            Some(s @ Value::Object(_)) => vec![s.clone()],
            _ => vec![],
        };
        for (i, s) in stmts.iter().enumerate() {
            if !applies(s, action, resource, ctx) {
                continue;
            }
            let sid = s
                .get("Sid")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| i.to_string());
            let at = format!("{label}#{sid}");
            if s.get("Effect").and_then(Value::as_str) == Some("Deny") {
                return Decision::Deny {
                    reason: "explicit deny".into(),
                    matched: vec![at],
                };
            }
            allows.push(at);
        }
    }
    if allows.is_empty() {
        Decision::Deny {
            reason: format!("no identity-based policy allows the {action} action"),
            matched: docs.iter().map(|(l, _)| l.clone()).collect(),
        }
    } else {
        Decision::Allow { matched: allows }
    }
}

/// The caller as resource-policy `Principal` elements name it.
pub struct Caller<'a> {
    /// Role ARN for assumed roles, user ARN for users, `arn:aws:iam::<acct>:root` for root.
    pub arn: &'a str,
    pub account: &'a str,
}

/// Whether a resource-policy statement names the caller. An account principal grants nothing
/// to the account's users and roles by itself (it delegates to their identity policies) but
/// its denies apply to all of them.
fn names_caller(stmt: &Value, caller: &Caller, deny: bool) -> bool {
    let matches = |p: &Value| -> bool {
        let aws = match p {
            Value::String(s) if s == "*" => return true,
            Value::Object(o) => o.get("AWS"),
            _ => None,
        };
        strings(aws).iter().any(|a| {
            let root = format!("arn:aws:iam::{}:root", caller.account);
            *a == "*"
                || a.eq_ignore_ascii_case(caller.arn)
                || ((*a == caller.account || *a == root) && (deny || caller.arn == root))
        })
    };
    match (stmt.get("Principal"), stmt.get("NotPrincipal")) {
        (Some(p), _) => matches(p),
        (None, Some(n)) => !matches(n),
        _ => false,
    }
}

/// Statements of a resource policy that name `caller`: (explicit deny, allow) labels.
pub fn evaluate_resource_policy(
    label: &str,
    doc: &Value,
    caller: &Caller,
    action: &str,
    resource: Option<&str>,
    ctx: &BTreeMap<String, String>,
) -> (Option<String>, Vec<String>) {
    let stmts = match doc.get("Statement") {
        Some(Value::Array(a)) => a.clone(),
        Some(s @ Value::Object(_)) => vec![s.clone()],
        _ => vec![],
    };
    let mut allows = Vec::new();
    for (i, s) in stmts.iter().enumerate() {
        let deny = match s.get("Effect").and_then(Value::as_str) {
            Some("Deny") => true,
            Some("Allow") => false,
            _ => continue,
        };
        if !names_caller(s, caller, deny) || !applies(s, action, resource, ctx) {
            continue;
        }
        let sid = s
            .get("Sid")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| i.to_string());
        let at = format!("{label}#{sid}");
        if deny {
            return (Some(at), allows);
        }
        allows.push(at);
    }
    (None, allows)
}

fn parse_doc(v: &Value) -> Option<Value> {
    match v {
        Value::String(s) => serde_json::from_str(s).ok(),
        Value::Object(_) => Some(v.clone()),
        _ => None,
    }
}

impl AwsEvaluator {
    /// The document of an AWS managed or customer managed policy.
    fn policy_doc(&self, sb: &SandboxId, account: &str, arn: &str) -> Option<Value> {
        let pname = arn.rsplit('/').next().unwrap_or_default();
        if arn.contains(":iam::aws:policy/") {
            return managed_policy(pname);
        }
        self.crud
            .get(sb, "policy", &format!("{account}/{pname}"))
            .and_then(|p| p.body.get("_PolicyDocument").and_then(parse_doc))
    }

    /// The identity policies of a stored user, group or role, and its permissions boundary.
    #[allow(clippy::type_complexity)]
    pub fn principal_documents(
        &self,
        sb: &SandboxId,
        account: &str,
        kind: &str,
        name: &str,
    ) -> Option<(Vec<(String, Value)>, Option<(String, Value)>)> {
        let rec = self.crud.get(sb, kind, &format!("{account}/{name}"))?;
        let boundary = rec.body["PermissionsBoundary"]["PermissionsBoundaryArn"]
            .as_str()
            .map(|arn| {
                let doc = self.policy_doc(sb, account, arn).unwrap_or_default();
                (arn.to_string(), doc)
            });
        Some((self.documents(sb, account, kind, name, &rec.body), boundary))
    }

    /// Policy documents of the role, user or group with `body` (a stored IAM record), a user's
    /// groups included.
    fn documents(
        &self,
        sb: &SandboxId,
        account: &str,
        kind: &str,
        name: &str,
        body: &Value,
    ) -> Vec<(String, Value)> {
        let mut docs = Vec::new();
        for arn in strings(body.get("_attached")) {
            if let Some(d) = self.policy_doc(sb, account, arn) {
                docs.push((arn.to_string(), d));
            }
        }
        if let Some(inline) = body.get("_inline").and_then(Value::as_object) {
            for (pname, d) in inline {
                if let Some(d) = parse_doc(d) {
                    docs.push((format!("{kind}/{name}/inline/{pname}"), d));
                }
            }
        }
        if kind == "user" {
            for group in strings(body.get("_groups")) {
                if let Some(rec) = self.crud.get(sb, "group", &format!("{account}/{group}")) {
                    docs.extend(self.documents(sb, account, "group", group, &rec.body));
                }
            }
        }
        docs
    }
}

/// The resource a request names, resolved to its ARN and stored resource policy.
struct Target {
    arn: String,
    account: String,
    policy: Option<Value>,
    tags: Vec<(String, String)>,
}

/// A bucket's tags, which count only while ABAC is enabled on it. They are kept as
/// `PutBucketTagging` sent them (`TagSet.Tag`) or as a list (`TagSet`).
fn bucket_abac_tags(bucket: &Value) -> Vec<(String, String)> {
    if bucket["AbacStatus"] != "Enabled" {
        return Vec::new();
    }
    let set = &bucket["Tagging"]["TagSet"];
    match set.get("Tag").unwrap_or(set) {
        one @ Value::Object(o) if o.contains_key("Key") => {
            tag_pairs(Some(&Value::Array(vec![one.clone()])))
        }
        list => tag_pairs(Some(list)),
    }
}

fn tag_pairs(v: Option<&Value>) -> Vec<(String, String)> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|t| Some((t["Key"].as_str()?.into(), t["Value"].as_str()?.into())))
            .collect(),
        Some(Value::Object(o)) => o
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.into())))
            .collect(),
        _ => vec![],
    }
}

impl AwsEvaluator {
    fn find(&self, sb: &SandboxId, ty: &str, field: &str, arn: &str) -> Option<Value> {
        self.crud
            .list(sb, ty, "")
            .into_iter()
            .find(|r| r.body.get(field).and_then(Value::as_str) == Some(arn))
            .map(|r| r.body)
    }

    /// The role `sts:AssumeRole` names, with its trust policy as the resource policy.
    fn role_trust(&self, sb: &SandboxId, resource: &str) -> Option<Target> {
        let account = resource.strip_prefix("arn:aws:iam::")?.split(':').next()?;
        let name = resource.split_once(":role/")?.1.rsplit('/').next()?;
        let role = self.crud.get(sb, "role", &format!("{account}/{name}"))?;
        let mut trust = role
            .body
            .get("AssumeRolePolicyDocument")
            .and_then(parse_doc)
            .unwrap_or_default();
        // A trust policy names no resource: it is about its own role.
        let statements = match trust.get_mut("Statement") {
            Some(Value::Array(a)) => a.iter_mut().collect(),
            Some(one) => vec![one],
            None => vec![],
        };
        for s in statements {
            if let Some(s) = s.as_object_mut() {
                if !s.contains_key("NotResource") {
                    s.insert("Resource".into(), Value::String("*".into()));
                }
            }
        }
        Some(Target {
            arn: resource.to_string(),
            account: account.to_string(),
            policy: Some(trust),
            tags: tag_pairs(role.body.get("Tags")),
        })
    }

    /// An event bus and its resource policy, by name or ARN; no name is the default bus.
    fn bus_target(&self, sb: &SandboxId, account: &str, region: &str, bus: &str) -> Target {
        let arn = if bus.starts_with("arn:") {
            bus.to_string()
        } else {
            let name = if bus.is_empty() || bus == "*" {
                "default"
            } else {
                bus
            };
            format!("arn:aws:events:{region}:{account}:event-bus/{name}")
        };
        let body = self.find(sb, "event-bus", "Arn", &arn);
        let policy = body
            .as_ref()
            .and_then(|b| b["_Statements"].as_array())
            .filter(|s| !s.is_empty())
            .map(|s| serde_json::json!({"Version": "2012-10-17", "Statement": s}));
        Target {
            tags: tag_pairs(body.as_ref().and_then(|b| b.get("Tags"))),
            account: arn.split(':').nth(4).unwrap_or(account).to_string(),
            arn,
            policy,
        }
    }

    /// A function (or one of its versions or aliases) with the statements of its resource
    /// policy.
    fn function_target(
        &self,
        sb: &SandboxId,
        account: &str,
        region: &str,
        resource: &str,
    ) -> Option<Target> {
        let named = match resource.split_once(":function:") {
            Some((_, rest)) => rest,
            None if resource.starts_with("arn:") || resource.contains('/') => return None,
            None => resource,
        };
        let (name, qualifier) = named
            .split_once(':')
            .map_or((named, None), |(n, q)| (n, Some(q)));
        let function = format!("arn:aws:lambda:{region}:{account}:function:{name}");
        let body = self.find(sb, "function", "FunctionArn", &function)?;
        let arn = match qualifier {
            Some(q) if q != "$LATEST" => format!("{function}:{q}"),
            _ => function,
        };
        let statements: Vec<&Value> = body["_policy"]
            .as_array()?
            .iter()
            .filter(|s| s["Resource"] == arn.as_str())
            .collect();
        if statements.is_empty() {
            return None;
        }
        Some(Target {
            policy: Some(serde_json::json!({"Version": "2012-10-17", "Statement": statements})),
            account: account.to_string(),
            arn,
            tags: Vec::new(),
        })
    }

    /// For an S3 request made through an access point: the access point as the resource with
    /// its policy, the bucket's policy and resource, and the access point's ARN.
    fn access_point(
        &self,
        sb: &SandboxId,
        account: &str,
        region: &str,
        resource: &str,
    ) -> Option<(Target, (Option<Value>, String), String)> {
        let path = resource.strip_prefix("arn:aws:s3:::").unwrap_or(resource);
        let split = match path.starts_with("arn:") {
            true => path.split_once("/object/"),
            false => path.split_once('/'),
        };
        let (name, key) = split.map_or((path, None), |(n, k)| (n, Some(k)));
        let real = format!("arn:aws:s3:::{name}");
        if self.find(sb, "bucket", "BucketArn", &real).is_some() {
            return None;
        }
        let via = mcle_s3::points::Points::new(&self.host).resolve(sb, account, region, name)?;
        let bucket_arn = format!("arn:aws:s3:::{}", via.bucket);
        let policy = self
            .find(sb, "bucket", "BucketArn", &bucket_arn)
            .and_then(|b| b.get("Policy").and_then(parse_doc));
        let on = key.map_or(bucket_arn.clone(), |k| format!("{bucket_arn}/{k}"));
        let target = Target {
            arn: key.map_or(via.arn.clone(), |k| format!("{}/object/{k}", via.arn)),
            account: account.to_string(),
            policy: via.record.get("Policy").and_then(parse_doc),
            tags: Vec::new(),
        };
        Some((target, (policy, on), via.arn))
    }

    /// Resolves the request's resource for services that keep resource policies.
    fn target(
        &self,
        sb: &SandboxId,
        service: &str,
        account: &str,
        region: &str,
        resource: &str,
    ) -> Option<Target> {
        let arn_of = |kind: &str, name: &str| format!("arn:aws:{kind}:{region}:{account}:{name}");
        let (arn, ty, field, policy_at, tags_at): (String, &str, &str, &[&str], &str) =
            match service {
                "s3" => {
                    let path = resource.strip_prefix("arn:aws:s3:::").unwrap_or(resource);
                    let bucket = path.split('/').next().unwrap_or_default();
                    let body =
                        self.find(sb, "bucket", "BucketArn", &format!("arn:aws:s3:::{bucket}"));
                    return Some(Target {
                        arn: format!("arn:aws:s3:::{path}"),
                        account: account.to_string(),
                        policy: body
                            .as_ref()
                            .and_then(|b| b.get("Policy"))
                            .and_then(parse_doc),
                        tags: body.as_ref().map(bucket_abac_tags).unwrap_or_default(),
                    });
                }
                "sqs" => {
                    let arn = if resource.starts_with("arn:") {
                        resource.to_string()
                    } else {
                        // A queue URL ends in the owner's account and the queue's name.
                        let mut parts = resource.trim_end_matches('/').rsplit('/');
                        let name = parts.next().unwrap_or(resource);
                        let owner = parts
                            .next()
                            .filter(|a| a.len() == 12 && a.bytes().all(|b| b.is_ascii_digit()))
                            .unwrap_or(account);
                        format!("arn:aws:sqs:{region}:{owner}:{name}")
                    };
                    (arn, "queue", "QueueArn", &["Attributes", "Policy"], "Tags")
                }
                "cloudformation" => {
                    let arn = if resource.starts_with("arn:") {
                        resource.to_string()
                    } else {
                        arn_of("cloudformation", &format!("stack/{resource}/-"))
                    };
                    return Some(Target {
                        arn,
                        account: account.to_string(),
                        policy: None,
                        tags: Vec::new(),
                    });
                }
                "sns" => (
                    resource.to_string(),
                    "topic",
                    "TopicArn",
                    &["Attributes", "Policy"],
                    "Tags",
                ),
                "kms" => {
                    let arn = if resource.starts_with("arn:") && resource.contains(":key/") {
                        resource.to_string()
                    } else if let Some(i) = resource.find("alias/") {
                        // An alias name is only unique within its account and region.
                        let alias = if resource.starts_with("arn:") {
                            resource.to_string()
                        } else {
                            arn_of("kms", &resource[i..])
                        };
                        let target = self
                            .find(sb, "alias", "AliasArn", &alias)
                            .and_then(|a| a["TargetKeyId"].as_str().map(str::to_string))?;
                        arn_of("kms", &format!("key/{target}"))
                    } else {
                        arn_of("kms", &format!("key/{resource}"))
                    };
                    (arn, "key", "Arn", &["Policy"], "Tags")
                }
                crate::es::DATA_SERVICE => return self.domain_target(sb, account, resource),
                "secretsmanager" => {
                    // So is a secret name.
                    let here = |arn: &str| {
                        let mut parts = arn.split(':').skip(3);
                        parts.next() == Some(region) && parts.next() == Some(account)
                    };
                    let body = self.crud.list(sb, "secret", "").into_iter().find(|r| {
                        let arn = r.body["ARN"].as_str().unwrap_or_default();
                        arn == resource || (r.body["Name"].as_str() == Some(resource) && here(arn))
                    })?;
                    return Some(Target {
                        arn: body.body["ARN"].as_str().unwrap_or(resource).to_string(),
                        account: account.to_string(),
                        policy: body.body.get("ResourcePolicy").and_then(parse_doc),
                        tags: tag_pairs(body.body.get("Tags")),
                    });
                }
                "sts" => return self.role_trust(sb, resource),
                // Only a function with a resource policy is a target.
                "lambda" => return self.function_target(sb, account, region, resource),
                // `PutEvents` names each entry as `bus|source|detail-type`.
                "events" => {
                    let bus = resource.split_once('|')?.0;
                    return Some(self.bus_target(sb, account, region, bus));
                }
                // Only a table with a policy is a target; others are judged by name alone.
                "dynamodb" => {
                    let arn = if resource.starts_with("arn:") {
                        resource.to_string()
                    } else {
                        let name = resource.strip_prefix("table/").unwrap_or(resource);
                        arn_of("dynamodb", &format!("table/{name}"))
                    };
                    let table = arn.split("/index/").next()?.split("/backup/").next()?;
                    let policy = self.find(sb, "table", "TableArn", table)?;
                    let policy = parse_doc(policy.get("_ResourcePolicy")?)?;
                    // An operation that names no index is on the table itself.
                    let arn = arn.strip_suffix("/index/*").unwrap_or(&arn).to_string();
                    return Some(Target {
                        account: arn.split(':').nth(4).unwrap_or(account).to_string(),
                        arn,
                        policy: Some(policy),
                        tags: Vec::new(),
                    });
                }
                _ => return None,
            };
        let body = self.find(sb, ty, field, &arn);
        let policy = body
            .as_ref()
            .and_then(|b| policy_at.iter().try_fold(b, |v, k| v.get(*k)))
            .and_then(parse_doc)
            // The default key policy only delegates to IAM in the key's account.
            .filter(|d| d["Id"] != "key-default-1");
        let owner = arn.split(':').nth(4).unwrap_or(account).to_string();
        Some(Target {
            tags: tag_pairs(body.as_ref().and_then(|b| b.get(tags_at))),
            arn,
            account: owner,
            policy,
        })
    }
}

/// The permission manifest hands over each PartiQL statement as the resource: the action
/// becomes its verb's and the resource its table.
fn partiql_request(req: &AuthzRequest) -> AuthzRequest {
    let mut out = req.clone();
    let statement = req.resource.as_deref().unwrap_or_default();
    if let Some(head) = crate::partiql::tokens(statement).and_then(|t| crate::partiql::head(&t)) {
        out.action = head.verb.iam_action().into();
        out.resource = Some(match head.index {
            Some(index) => format!("{}/index/{index}", head.table),
            None => head.table,
        });
    }
    out
}

/// Whether a signed caller names a role outside its own account.
fn of_another_account(req: &AuthzRequest) -> bool {
    if req.principal.id.is_empty() || req.principal.kind == "anonymous" {
        return false;
    }
    let own = match (&req.principal.account, &req.scope) {
        (Some(account), _) => account,
        (None, Scope::Aws { account, .. }) => account,
        _ => return false,
    };
    let arn = req.resource.as_deref().unwrap_or_default();
    arn.starts_with("arn:")
        && arn
            .split(':')
            .nth(4)
            .is_some_and(|a| !a.is_empty() && a != "*" && a != own)
}

impl AuthzEvaluator for AwsEvaluator {
    fn cloud(&self) -> CloudId {
        CloudId::AWS
    }

    fn evaluate(&self, req: &AuthzRequest, policies: &PolicySet) -> Decision {
        let to = req.principal.claims[crate::targets::PASSED_TO_CLAIM].as_str();
        let named_to = |r: &AuthzRequest| r.context.contains_key("iam:PassedToService");
        let d = if req.action == "iam:PassRole" && (to.is_some() || named_to(req)) {
            let mut req = req.clone();
            if let Some(to) = to {
                let key = "iam:PassedToService".to_string();
                req.context.entry(key).or_insert_with(|| to.into());
            }
            self.pass_role(&req, policies)
        } else if req.action.starts_with("dynamodb:PartiQL") {
            self.single(&partiql_request(req), policies)
        } else {
            self.single(req, policies)
        };
        match d {
            // A permission only some requests of the operation use: a deny still refuses it.
            Decision::Deny { reason, .. }
                if req.context.contains_key("mcle:deny-only")
                    && !reason.starts_with("explicit deny") =>
            {
                Decision::Allow { matched: vec![] }
            }
            d => d,
        }
    }
}

impl AwsEvaluator {
    /// A role handed to a service by a request (a declared permission, RFC 0018).
    fn pass_role(&self, req: &AuthzRequest, policies: &PolicySet) -> Decision {
        let named = req.resource.as_deref().unwrap_or_default();
        // API Gateway passing on the caller's own identity: no role changes hands.
        if named == "arn:aws:iam::*:user/*"
            && req.context.get("iam:PassedToService").map(String::as_str)
                == Some("apigateway.amazonaws.com")
        {
            return Decision::Allow { matched: vec![] };
        }
        if of_another_account(req) {
            return Decision::Deny {
                reason: "cross-account iam:PassRole is not allowed".into(),
                matched: vec![],
            };
        }
        let mut role = req.clone();
        // The role is IAM's, whichever service's request carries it.
        role.context.insert("mcle:service".into(), "iam".into());
        if req.context.contains_key("mcle:instance-profile") {
            return self.pass_profile(role, policies);
        }
        // Something that is no ARN, or one that is not the stored role's own, could be any role.
        if !named.starts_with("arn:") || !self.names_its_role(&role) {
            let owner = named
                .split(':')
                .nth(4)
                .filter(|_| named.starts_with("arn:"));
            role.resource = Some(match owner {
                Some(account) => format!("arn:aws:iam::{account}:role/*"),
                None => "role/*".into(),
            });
        }
        self.single(&role, policies)
    }

    /// Services find a role by its account and the name its ARN ends in. Whether that role, if
    /// there is one, is the one the ARN spells out. A role made later is compared when the service
    /// runs as it ([`crate::targets::ROLE_ARN_CLAIM`]).
    fn names_its_role(&self, req: &AuthzRequest) -> bool {
        let arn = req.resource.as_deref().unwrap_or_default();
        let sb = SandboxId(
            req.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        let account = arn.split(':').nth(4).unwrap_or_default();
        let name = arn.rsplit('/').next().unwrap_or_default();
        self.crud
            .get(&sb, "role", &format!("{account}/{name}"))
            .is_none_or(|role| role.body["Arn"].as_str() == Some(arn))
    }

    /// Handing over an instance profile hands over its roles. A profile MCLE does not hold, or
    /// one without a role, could come to hold any.
    fn pass_profile(&self, mut role: AuthzRequest, policies: &PolicySet) -> Decision {
        let sb = SandboxId(
            role.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        let roles = role
            .resource
            .as_deref()
            .and_then(|arn| self.profile_roles(&sb, arn))
            .unwrap_or_default();
        if roles.is_empty() {
            role.resource = Some("role/*".into());
            return self.single(&role, policies);
        }
        let mut matched = Vec::new();
        for arn in roles {
            role.resource = Some(arn.clone());
            match self.single(&role, policies) {
                Decision::Allow { matched: m } => matched.extend(m),
                Decision::Deny { reason, matched } => {
                    return Decision::Deny {
                        reason: format!("{reason} (role {arn})"),
                        matched,
                    }
                }
            }
        }
        Decision::Allow { matched }
    }

    /// The role ARNs in the instance profile `arn` names.
    fn profile_roles(&self, sb: &SandboxId, arn: &str) -> Option<Vec<String>> {
        let (account, path) = arn
            .strip_prefix("arn:aws:iam::")?
            .split_once(":instance-profile/")?;
        let name = path.rsplit('/').next().unwrap_or(path);
        let profile = self
            .crud
            .get(sb, "instance_profile", &format!("{account}/{name}"))?;
        // Only the name alone, or the profile's own ARN: another path names no profile.
        if path != name && profile.body["Arn"].as_str() != Some(arn) {
            return None;
        }
        strings(profile.body.get("_roles"))
            .into_iter()
            .map(|r| {
                let role = self.crud.get(sb, "role", &format!("{account}/{r}"))?;
                role.body["Arn"].as_str().map(str::to_string)
            })
            .collect()
    }

    /// `execute-api:Invoke` on a route of an API of account `owner`.
    fn may_connect(
        &self,
        req: &AuthzRequest,
        owner: &str,
        arn: String,
        policies: &PolicySet,
    ) -> Decision {
        let deny = |reason: &str| Decision::Deny {
            reason: reason.into(),
            matched: vec![],
        };
        if req.principal.kind == "anonymous" {
            return deny("the request is not signed");
        }
        if req.principal.account.as_deref() != Some(owner) {
            return deny("cross-account access to a WebSocket API is not allowed");
        }
        let mut own = req.clone();
        own.resource = Some(arn);
        own.context
            .insert("mcle:service".into(), "execute-api".into());
        self.single(&own, policies)
    }

    /// The domain and path a domain endpoint request names, as
    /// `arn:aws:es:<region>:<account>:domain/<name>/<path>`.
    fn domain_target(&self, sb: &SandboxId, account: &str, resource: &str) -> Option<Target> {
        let (head, path) = resource.split_once(":domain/")?;
        let region = head.split(':').nth(3)?;
        let (name, path) = path.split_once('/')?;
        let record = crate::es::find(&self.crud, sb, account, region, name)?.body;
        let domain = record["ARN"].as_str()?;
        Some(Target {
            arn: format!("{domain}/{}", crate::es::judged_path(path)),
            account: domain.split(':').nth(4).unwrap_or(account).to_string(),
            policy: record.get("AccessPolicies").and_then(parse_doc),
            tags: tag_pairs(record.get("TagList")),
        })
    }

    fn unsigned_domain_request(&self, req: &AuthzRequest) -> Decision {
        let sb = SandboxId(
            req.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        let account = match &req.scope {
            Scope::Aws { account, .. } => account.as_str(),
            _ => "",
        };
        let resource = req.resource.as_deref().unwrap_or_default();
        let denied = |reason: &str| Decision::Deny {
            reason: reason.into(),
            matched: vec![],
        };
        let Some(target) = self.domain_target(&sb, account, resource) else {
            // The endpoint answers that there is no such domain.
            return Decision::Allow { matched: vec![] };
        };
        let Some(doc) = &target.policy else {
            return denied("the domain has no access policy that allows unsigned requests");
        };
        // No name and no account: only a statement for everyone names this caller.
        let nobody = Caller {
            arn: "",
            account: "",
        };
        let (deny, allows) = evaluate_resource_policy(
            &format!("{}#policy", target.arn),
            doc,
            &nobody,
            &req.action,
            Some(&target.arn),
            &req.context,
        );
        match deny {
            Some(at) => Decision::Deny {
                reason: "explicit deny in a resource-based policy".into(),
                matched: vec![at],
            },
            None if allows.is_empty() => {
                denied("the domain access policy does not allow unsigned requests")
            }
            None => Decision::Allow { matched: allows },
        }
    }

    fn single(&self, req: &AuthzRequest, policies: &PolicySet) -> Decision {
        if req.principal.claims[crate::keys::STATUS_CLAIM] == "Inactive" {
            return Decision::Deny {
                reason: "the access key is inactive".into(),
                matched: vec![],
            };
        }
        // A user needs no permission for `GetSessionToken` with an access key, and no policy
        // refuses it.
        if req.action == "sts:GetSessionToken"
            && req
                .principal
                .access_key
                .as_deref()
                .is_some_and(|k| crate::sessions::lookup(&self.host, k).is_none())
        {
            return Decision::Allow {
                matched: vec!["no permission needed".into()],
            };
        }
        let arn = req.principal.id.as_str();
        let (account, region) = match &req.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => (String::new(), String::new()),
        };
        let account = req.principal.account.clone().unwrap_or(account);
        // API Gateway requests are public; what needs permission is the functions they invoke.
        if req.context.get("mcle:service").map(String::as_str) == Some(crate::apigw::DATA_SERVICE) {
            let sb = SandboxId(
                req.context
                    .get("mcle:sandbox")
                    .cloned()
                    .unwrap_or_else(|| "default".into()),
            );
            let resource = req.resource.as_deref().unwrap_or_default();
            let mut matched = Vec::new();
            // A WebSocket `$connect` under AWS_IAM also needs the caller's own permission.
            if let Some((owner, arn)) = crate::apigw::iam_connect(&self.host, &sb, resource) {
                match self.may_connect(req, &owner, arn, policies) {
                    Decision::Allow { matched: m } => matched = m,
                    deny => return deny,
                }
            }
            return match crate::apigw::invoke_permission(&self.host, &self.crud, &sb, resource) {
                Decision::Allow { matched: m } => {
                    matched.extend(m);
                    Decision::Allow { matched }
                }
                deny => deny,
            };
        }
        // A domain endpoint is public: an unsigned request gets what the access policy grants
        // everyone.
        if req.context.get("mcle:service").map(String::as_str) == Some(crate::es::DATA_SERVICE)
            && (arn.is_empty() || req.principal.kind == "anonymous")
        {
            return self.unsigned_domain_request(req);
        }
        // Unauthenticated callers (the default test credentials) are not restricted.
        if arn.is_empty() || req.principal.kind == "anonymous" {
            return Decision::Allow {
                matched: vec!["anonymous".into()],
            };
        }
        let sb = SandboxId(
            req.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        let service = req.context.get("mcle:service").map_or("", String::as_str);
        let target = req
            .resource
            .as_deref()
            .filter(|r| *r != req.scope.to_string())
            .and_then(|r| self.target(&sb, service, &account, &region, r));
        let point = match (service, req.resource.as_deref()) {
            ("s3", Some(r)) => self.access_point(&sb, &account, &region, r),
            _ => None,
        };
        let (target, on_bucket, via) = match point {
            Some((through, on_bucket, via)) => (Some(through), Some(on_bucket), Some(via)),
            None => (target, None, None),
        };
        let resource = target.as_ref().map(|t| t.arn.clone()).or_else(|| {
            req.resource
                .as_deref()
                .and_then(|r| crate::arn::resource_arn(&req.action, &req.scope, r))
        });
        let mut ctx = req.context.clone();
        let serial = ctx.remove(MFA_SERIAL);
        let code = ctx.remove(MFA_CODE);
        // A request's own `iam:PassRole` need names the service. The internal call that checks a
        // stack's role does not, and only CloudFormation makes it.
        if service == "iam" && req.action == "iam:PassRole" {
            ctx.entry("iam:PassedToService".into())
                .or_insert_with(|| "cloudformation.amazonaws.com".into());
        }
        ctx.insert("aws:PrincipalAccount".into(), account.clone());
        ctx.insert("aws:RequestedRegion".into(), region);
        if let Some(arn) = &via {
            ctx.insert("s3:DataAccessPointArn".into(), arn.clone());
            ctx.insert("s3:DataAccessPointAccount".into(), account.clone());
        }
        if service == "events" {
            let mut parts = req.resource.as_deref().unwrap_or_default().splitn(3, '|');
            for key in ["events:source", "events:detail-type"] {
                if let Some(v) = parts.nth(usize::from(key == "events:source")) {
                    ctx.insert(key.into(), v.into());
                }
            }
        }
        if let Some(t) = &target {
            ctx.insert("aws:ResourceAccount".into(), t.account.clone());
            for (k, v) in &t.tags {
                ctx.insert(format!("aws:ResourceTag/{k}"), v.clone());
                if service == "s3" {
                    ctx.insert(format!("s3:BucketTag/{k}"), v.clone());
                }
            }
        }

        if let Some(d @ Decision::Deny { .. }) = crate::orgs::scp_decision(
            &self.host,
            &sb,
            &account,
            &req.action,
            resource.as_deref(),
            &ctx,
        ) {
            return d;
        }
        let mut limits = Vec::new();
        let session = req
            .principal
            .access_key
            .as_deref()
            .and_then(|k| crate::sessions::lookup(&self.host, k));
        if session
            .as_ref()
            .and_then(|s| s.sandbox.as_ref())
            .is_some_and(|own| *own != sb.0)
        {
            return Decision::Deny {
                reason: "explicit deny: the credentials were issued in another sandbox".into(),
                matched: vec![],
            };
        }
        if let Some(s) = &session {
            // Only temporary credentials carry the MFA keys, as on AWS.
            ctx.insert(
                "aws:MultiFactorAuthPresent".into(),
                s.mfa_at.is_some().to_string(),
            );
            if let Some(at) = s.mfa_at {
                let age = self.host.clock.now().unix_timestamp() - at;
                ctx.insert("aws:MultiFactorAuthAge".into(), age.max(0).to_string());
            }
            for (k, v) in &s.tags {
                ctx.insert(format!("aws:PrincipalTag/{k}"), v.clone());
            }
            let mut docs: Vec<(String, Value)> = s
                .policy
                .as_deref()
                .and_then(|p| serde_json::from_str(p).ok())
                .map(|d| ("session/inline".to_string(), d))
                .into_iter()
                .collect();
            for a in &s.policy_arns {
                if let Some(d) = self.policy_doc(&sb, &account, a) {
                    docs.push((a.clone(), d));
                }
            }
            // A federation token has only what its session policies also allow.
            if s.policy.is_some() || !s.policy_arns.is_empty() || s.parent.is_some() {
                limits.push(Limit {
                    kind: "session policy",
                    docs,
                });
            }
        }

        if let (Some(serial), Some(code)) = (serial, code) {
            if req.action == "sts:AssumeRole"
                && crate::mfa::accepts(
                    &self.host,
                    &sb,
                    &account,
                    &serial,
                    &code,
                    req.principal.claims["user_id"].as_str(),
                )
            {
                ctx.insert("aws:MultiFactorAuthPresent".into(), "true".into());
                ctx.insert("aws:MultiFactorAuthAge".into(), "0".into());
            }
        }

        let parent = session.as_ref().and_then(|s| s.parent.as_deref());
        if parent.is_some()
            && (service == "iam" || (service == "sts" && req.action != "sts:GetCallerIdentity"))
        {
            return Decision::Deny {
                reason: "federation tokens cannot call IAM or STS operations".into(),
                matched: vec![],
            };
        }
        let arn = parent.unwrap_or(arn);
        let root = format!("arn:aws:iam::{account}:root");
        let (kind, name) = if arn.ends_with(":root") {
            ("root", "")
        } else if let Some(rest) = arn.split(":assumed-role/").nth(1) {
            ("role", rest.split('/').next().unwrap_or_default())
        } else if arn.contains(":user/") {
            ("user", arn.rsplit('/').next().unwrap_or_default())
        } else {
            return Decision::Allow {
                matched: vec![format!("unrestricted principal {arn}")],
            };
        };
        let (caller_arn, identity) = if kind == "root" {
            ctx.insert("aws:PrincipalArn".into(), root.clone());
            (
                root.clone(),
                Decision::Allow {
                    matched: vec!["root".into()],
                },
            )
        } else {
            let Some(rec) = self.crud.get(&sb, kind, &format!("{account}/{name}")) else {
                return Decision::Deny {
                    reason: format!("IAM {kind} {name} does not exist"),
                    matched: vec![],
                };
            };
            let given = session
                .as_ref()
                .and_then(|s| s.role_arn.as_deref())
                .or_else(|| req.principal.claims[crate::targets::ROLE_ARN_CLAIM].as_str())
                .filter(|a| kind == "role" && a.starts_with("arn:"));
            if let Some(given) = given {
                if rec.body["Arn"].as_str().is_some_and(|own| own != given) {
                    return Decision::Deny {
                        reason: format!("IAM role {given} does not exist"),
                        matched: vec![],
                    };
                }
            }
            let principal_arn = rec
                .body
                .get("Arn")
                .and_then(Value::as_str)
                .unwrap_or(arn)
                .to_string();
            ctx.insert("aws:PrincipalArn".into(), principal_arn.clone());
            for (k, v) in tag_pairs(rec.body.get("Tags")) {
                ctx.entry(format!("aws:PrincipalTag/{k}")).or_insert(v);
            }
            if let Some(b) = rec.body["PermissionsBoundary"]["PermissionsBoundaryArn"].as_str() {
                limits.push(Limit {
                    kind: "permissions boundary",
                    docs: self
                        .policy_doc(&sb, &account, b)
                        .map(|d| (b.to_string(), d))
                        .into_iter()
                        .collect(),
                });
            }
            if kind == "user" {
                ctx.insert("aws:username".into(), name.to_string());
            }
            let docs = self.documents(&sb, &account, kind, name, &rec.body);
            let d = evaluate_documents(&docs, &req.action, resource.as_deref(), &ctx);
            if let Decision::Deny { reason, matched } = &d {
                if reason == "explicit deny" {
                    return Decision::Deny {
                        reason: "explicit deny in an identity-based policy".into(),
                        matched: matched.clone(),
                    };
                }
            }
            (principal_arn, d)
        };

        let action = req.action.as_str();
        let Some(target) = target else {
            return apply_limits(identity, &limits, action, resource.as_deref(), &ctx);
        };
        let caller = Caller {
            arn: &caller_arn,
            account: &account,
        };
        // The bucket's own policy still forbids what it forbids through an access point.
        if let Some((Some(doc), on)) = &on_bucket {
            let label = format!("{on}#policy");
            let (deny, _) = evaluate_resource_policy(&label, doc, &caller, action, Some(on), &ctx);
            if let Some(at) = deny {
                return Decision::Deny {
                    reason: "explicit deny in a resource-based policy".into(),
                    matched: vec![at],
                };
            }
        }
        let (deny, mut allows) = match &target.policy {
            Some(doc) => evaluate_resource_policy(
                &format!("{}#policy", target.arn),
                doc,
                &caller,
                &req.action,
                resource.as_deref(),
                &ctx,
            ),
            None => (None, vec![]),
        };
        if let Some(at) = deny {
            return Decision::Deny {
                reason: "explicit deny in a resource-based policy".into(),
                matched: vec![at],
            };
        }
        let cross_account = target.account != account && !target.account.is_empty();
        // What is shared with an account is shared with whoever that account allows to use it.
        if service != "sts" && cross_account && allows.is_empty() {
            if let Some(doc) = &target.policy {
                let caller = Caller {
                    arn: &root,
                    account: &account,
                };
                let label = format!("{}#policy", target.arn);
                allows = evaluate_resource_policy(
                    &label,
                    doc,
                    &caller,
                    action,
                    resource.as_deref(),
                    &ctx,
                )
                .1;
            }
        }
        // Unlike other resource policies, a role's trust policy has to allow the caller even in
        // the role's own account. Naming the caller's account leaves it to the caller's policies.
        if action == "sts:AssumeRole" && service == "sts" && kind != "root" {
            let names = |who: &str| {
                let caller = Caller {
                    arn: who,
                    account: &account,
                };
                target.policy.as_ref().map_or((None, vec![]), |doc| {
                    evaluate_resource_policy(
                        &format!("{}#policy", target.arn),
                        doc,
                        &caller,
                        action,
                        resource.as_deref(),
                        &ctx,
                    )
                })
            };
            // `arn` is the session's own, which a trust policy may name too.
            let (deny, by_session) = names(arn);
            if let Some(at) = deny {
                return Decision::Deny {
                    reason: "explicit deny in a resource-based policy".into(),
                    matched: vec![at],
                };
            }
            let direct = !allows.is_empty() || !by_session.is_empty();
            if !direct && names(&root).1.is_empty() {
                return Decision::Deny {
                    reason: "the role's trust policy does not allow sts:AssumeRole".into(),
                    matched: vec![format!("{}#policy", target.arn)],
                };
            }
            let d = match identity {
                Decision::Deny { .. } if direct && !cross_account => Decision::Allow {
                    matched: vec![format!("{}#policy", target.arn)],
                },
                d => d,
            };
            return apply_limits(d, &limits, action, resource.as_deref(), &ctx);
        }
        let d = match (identity, allows.is_empty(), cross_account) {
            (Decision::Allow { mut matched }, false, _) => {
                matched.extend(allows);
                Decision::Allow { matched }
            }
            (Decision::Allow { matched }, true, false) => Decision::Allow { matched },
            (_, false, false) => Decision::Allow { matched: allows },
            (Decision::Allow { .. }, true, true) => Decision::Deny {
                reason: format!("no resource-based policy allows the {} action", req.action),
                matched: vec![],
            },
            (d, _, _) => d,
        };
        // A grant stands in for a missing policy, within the caller's limits. Explicit denies
        // have returned by now.
        let d = match d {
            Decision::Deny { .. }
                if service == "kms"
                    && crate::grants::allows(
                        &self.host,
                        &sb,
                        &target.arn,
                        &req.principal.id,
                        action,
                    ) =>
            {
                Decision::Allow {
                    matched: vec!["a grant on the key".into()],
                }
            }
            d => d,
        };
        apply_limits(d, &limits, action, resource.as_deref(), &ctx)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_operators() {
        let ctx = BTreeMap::from([("aws:MultiFactorAuthAge".to_string(), "60".to_string())]);
        let holds = |op: &str, v: Value| condition_holds(op, "aws:MultiFactorAuthAge", &v, &ctx);
        assert_eq!(holds("NumericEquals", json!(60)), Some(true));
        assert_eq!(holds("NumericNotEquals", json!("60")), Some(false));
        assert_eq!(holds("NumericLessThan", json!("60")), Some(false));
        assert_eq!(holds("NumericLessThanEquals", json!(60)), Some(true));
        assert_eq!(holds("NumericGreaterThan", json!(59.5)), Some(true));
        assert_eq!(
            holds("NumericGreaterThanEquals", json!([100, 60])),
            Some(true)
        );
        assert_eq!(holds("NumericLessThanIfExists", json!("3600")), Some(true));
        assert_eq!(holds("NumericLessThan", json!("soon")), None);

        let none = BTreeMap::new();
        let absent = |op: &str, key: &str| condition_holds(op, key, &json!(1), &none);
        assert_eq!(
            absent("NumericLessThan", "aws:MultiFactorAuthAge"),
            Some(false)
        );
        assert_eq!(
            absent("NumericLessThanIfExists", "aws:MultiFactorAuthAge"),
            Some(true)
        );
        assert_eq!(
            absent("NumericNotEquals", "aws:MultiFactorAuthAge"),
            Some(true)
        );
        assert_eq!(absent("NumericLessThan", "s3:max-keys"), None);
    }

    #[test]
    fn many_stars_take_milliseconds() {
        let started = std::time::Instant::now();
        let (stars, long) = ("*a".repeat(200) + "*b", "a".repeat(10_000));
        assert!(!overlaps(stars.as_bytes(), long.as_bytes()));
        assert!(overlaps(stars.as_bytes(), (long + "b").as_bytes()));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn globs_overlap_when_one_string_fits_both() {
        let both = |a: &str, b: &str| overlaps(a.as_bytes(), b.as_bytes());
        assert!(both("a*c", "*b*") && both("a?", "*b") && both("*", ""));
        assert!(!both("a*c", "*b") && !both("a?", "b*") && !both("?", ""));
    }

    fn eval(doc: Value, action: &str, resource: Option<&str>) -> bool {
        let ctx: BTreeMap<String, String> =
            [("aws:RequestedRegion".to_string(), "us-east-1".to_string())].into();
        evaluate_documents(&[("p".into(), doc)], action, resource, &ctx).is_allow()
    }

    #[test]
    fn allow_deny_wildcards_and_conditions() {
        let doc = json!({"Statement": [
            {"Effect": "Allow", "Action": ["secretsmanager:Get*", "secretsmanager:Describe*"], "Resource": "arn:aws:secretsmanager:*:*:secret:app/*"},
            {"Effect": "Deny", "Action": "secretsmanager:GetSecretValue", "Resource": "*", "Condition": {"StringEquals": {"aws:RequestedRegion": "us-east-1"}}},
            {"Effect": "Allow", "NotAction": "iam:*", "Resource": "arn:aws:s3:::logs"},
        ]});
        assert!(eval(
            doc.clone(),
            "secretsmanager:DescribeSecret",
            Some("arn:aws:secretsmanager:us-east-1:1:secret:app/db-AbCdEf")
        ));
        assert!(eval(
            doc.clone(),
            "SecretsManager:describesecret",
            Some("arn:aws:secretsmanager:us-east-1:1:secret:app/db")
        ));
        // Only ARNs are resources: a bare name is not matched by its likeness to one.
        assert!(!eval(
            doc.clone(),
            "secretsmanager:DescribeSecret",
            Some("app/db")
        ));
        assert!(!eval(
            doc.clone(),
            "secretsmanager:GetSecretValue",
            Some("arn:aws:secretsmanager:us-east-1:1:secret:app/db")
        ));
        assert!(!eval(
            doc.clone(),
            "secretsmanager:DescribeSecret",
            Some("arn:aws:secretsmanager:us-east-1:1:secret:other")
        ));
        assert!(eval(doc.clone(), "s3:GetObject", Some("arn:aws:s3:::logs")));
        assert!(!eval(doc, "iam:GetRole", Some("arn:aws:s3:::logs")));
        assert!(glob("a*b?d", "aXXbcd", false) && !glob("a*b", "ab c", false));
    }

    #[test]
    fn resource_policy_principals() {
        let ctx = BTreeMap::new();
        let doc = json!({"Statement": [
            {"Sid": "role", "Effect": "Allow", "Principal": {"AWS": "arn:aws:iam::1:role/app"}, "Action": "sqs:SendMessage", "Resource": "*"},
            {"Sid": "acct", "Effect": "Allow", "Principal": {"AWS": "1"}, "Action": "sqs:*", "Resource": "*"},
            {"Sid": "deny", "Effect": "Deny", "Principal": {"AWS": "arn:aws:iam::1:root"}, "Action": "sqs:PurgeQueue", "Resource": "*"},
        ]});
        let app = Caller {
            arn: "arn:aws:iam::1:role/app",
            account: "1",
        };
        let other = Caller {
            arn: "arn:aws:iam::1:role/other",
            account: "1",
        };
        let run = |c: &Caller, a: &str| {
            evaluate_resource_policy("q", &doc, c, a, Some("arn:aws:sqs:r:1:q"), &ctx)
        };
        assert_eq!(run(&app, "sqs:SendMessage").1, vec!["q#role".to_string()]);
        assert!(run(&other, "sqs:SendMessage").1.is_empty());
        assert_eq!(run(&other, "sqs:PurgeQueue").0.as_deref(), Some("q#deny"));
    }
}
