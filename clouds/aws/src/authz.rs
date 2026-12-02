//! IAM policy evaluation for AWS principals (DESIGN.md §9.3, day-1 coverage).
//!
//! Identity-based policies only: managed (customer and the built-ins below) and inline
//! policies of the calling IAM role or user, as stored by the `iam` service. Explicit deny
//! wins, then any allow, else implicit deny. Supports wildcards, `NotAction`/`NotResource`
//! and the common string/ARN/bool condition operators with `IfExists`.
//!
//! Resources: ops whose manifest declares an ARN template are matched as ARNs; for others the
//! request carries only a name, which matches `*`, a pattern equal to it, or a pattern whose
//! final ARN segment matches it.

use mcle_engine_crud::CrudEngine;
use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CloudId, Decision, Host, PolicySet, SandboxId, Scope,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub struct AwsEvaluator {
    crud: CrudEngine,
}

impl AwsEvaluator {
    pub fn new(host: &Host) -> Self {
        AwsEvaluator {
            crud: CrudEngine::new(host),
        }
    }
}

/// AWS managed policies MCLE knows by name (approximations of the real documents).
pub fn managed_policy(name: &str) -> Option<Value> {
    let allow = |action: Value| json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": action, "Resource": "*"}]});
    Some(match name {
        "AdministratorAccess" => allow(json!("*")),
        "ReadOnlyAccess" => allow(json!([
            "*:Get*",
            "*:List*",
            "*:Describe*",
            "*:Head*",
            "*:BatchGet*"
        ])),
        "PowerUserAccess" => json!({"Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "NotAction": ["iam:*", "organizations:*", "account:*"], "Resource": "*"},
            {"Effect": "Allow", "Action": ["iam:CreateServiceLinkedRole", "iam:DeleteServiceLinkedRole", "iam:ListRoles", "organizations:DescribeOrganization"], "Resource": "*"}
        ]}),
        _ => return None,
    })
}

/// Case-insensitive glob with `*` and `?`.
fn glob(pattern: &str, value: &str, case_insensitive: bool) -> bool {
    let (p, v): (Vec<char>, Vec<char>) = if case_insensitive {
        (
            pattern.to_lowercase().chars().collect(),
            value.to_lowercase().chars().collect(),
        )
    } else {
        (pattern.chars().collect(), value.chars().collect())
    };
    let (mut pi, mut vi, mut star, mut mark) = (0, 0, None, 0);
    while vi < v.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == v[vi]) {
            pi += 1;
            vi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = vi;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            vi = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

fn strings(v: Option<&Value>) -> Vec<&str> {
    match v {
        Some(Value::String(s)) => vec![s],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    }
}

fn resource_matches(pattern: &str, resource: Option<&str>) -> bool {
    if pattern == "*" {
        return true;
    }
    let Some(r) = resource else { return false };
    if glob(pattern, r, false) {
        return true;
    }
    // Name-only resources match the final segment of an ARN pattern.
    !r.starts_with("arn:")
        && pattern
            .rsplit([':', '/'])
            .next()
            .is_some_and(|tail| glob(tail, r, false))
}

fn condition_holds(op: &str, key: &str, expected: &Value, ctx: &BTreeMap<String, String>) -> bool {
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
    let Some(actual) = actual else {
        return if_exists || op == "Null" && strings(Some(expected)).contains(&"true");
    };
    let want = strings(Some(expected));
    let any = |f: &dyn Fn(&str) -> bool| want.iter().any(|w| f(w));
    match op {
        "StringEquals" | "ArnEquals" => any(&|w| w == actual),
        "StringNotEquals" | "ArnNotEquals" => !any(&|w| w == actual),
        "StringEqualsIgnoreCase" => any(&|w| w.eq_ignore_ascii_case(actual)),
        "StringNotEqualsIgnoreCase" => !any(&|w| w.eq_ignore_ascii_case(actual)),
        "StringLike" | "ArnLike" => any(&|w| glob(w, actual, false)),
        "StringNotLike" | "ArnNotLike" => !any(&|w| glob(w, actual, false)),
        "Bool" => any(&|w| w.eq_ignore_ascii_case(actual)),
        "Null" => any(&|w| w == "false"),
        _ => false,
    }
}

/// Whether `stmt` applies to the request (ignoring its effect).
fn applies(
    stmt: &Value,
    action: &str,
    resource: Option<&str>,
    ctx: &BTreeMap<String, String>,
) -> bool {
    let action_ok = match (stmt.get("Action"), stmt.get("NotAction")) {
        (Some(a), _) => strings(Some(a)).iter().any(|p| glob(p, action, true)),
        (None, Some(n)) => !strings(Some(n)).iter().any(|p| glob(p, action, true)),
        _ => false,
    };
    let resource_ok = match (stmt.get("Resource"), stmt.get("NotResource")) {
        (Some(r), _) => strings(Some(r))
            .iter()
            .any(|p| resource_matches(p, resource)),
        (None, Some(n)) => !strings(Some(n))
            .iter()
            .any(|p| resource_matches(p, resource)),
        _ => false,
    };
    let conditions_ok = stmt
        .get("Condition")
        .and_then(Value::as_object)
        .is_none_or(|ops| {
            ops.iter().all(|(op, keys)| {
                keys.as_object()
                    .is_none_or(|k| k.iter().all(|(key, v)| condition_holds(op, key, v, ctx)))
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
            reason: format!("no identity-based policy allows {action}"),
            matched: docs.iter().map(|(l, _)| l.clone()).collect(),
        }
    } else {
        Decision::Allow { matched: allows }
    }
}

fn parse_doc(v: &Value) -> Option<Value> {
    match v {
        Value::String(s) => serde_json::from_str(s).ok(),
        Value::Object(_) => Some(v.clone()),
        _ => None,
    }
}

impl AwsEvaluator {
    /// Policy documents attached to the role or user with `body` (a stored IAM record).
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
            let pname = arn.rsplit('/').next().unwrap_or_default();
            let doc = if arn.contains(":iam::aws:policy/") {
                managed_policy(pname)
            } else {
                self.crud
                    .get(sb, "policy", &format!("{account}/{pname}"))
                    .and_then(|p| p.body.get("_PolicyDocument").and_then(parse_doc))
            };
            if let Some(d) = doc {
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
        docs
    }
}

impl AuthzEvaluator for AwsEvaluator {
    fn cloud(&self) -> CloudId {
        CloudId::AWS
    }

    fn evaluate(&self, req: &AuthzRequest, _policies: &PolicySet) -> Decision {
        let arn = req.principal.id.as_str();
        let (account, region) = match &req.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => (String::new(), String::new()),
        };
        let account = req.principal.account.clone().unwrap_or(account);
        // Root and unauthenticated callers (the default test credentials) are not restricted.
        if arn.ends_with(":root") || arn.is_empty() || req.principal.kind == "anonymous" {
            return Decision::Allow {
                matched: vec!["root".into()],
            };
        }
        let (kind, name) = if let Some(rest) = arn.split(":assumed-role/").nth(1) {
            ("role", rest.split('/').next().unwrap_or_default())
        } else if arn.contains(":user/") {
            ("user", arn.rsplit('/').next().unwrap_or_default())
        } else {
            return Decision::Allow {
                matched: vec![format!("unrestricted principal {arn}")],
            };
        };
        let sb = SandboxId(
            req.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        let Some(rec) = self.crud.get(&sb, kind, &format!("{account}/{name}")) else {
            return Decision::Deny {
                reason: format!("IAM {kind} {name} does not exist"),
                matched: vec![],
            };
        };
        let docs = self.documents(&sb, &account, kind, name, &rec.body);
        let mut ctx = req.context.clone();
        ctx.insert(
            "aws:PrincipalArn".into(),
            rec.body
                .get("Arn")
                .and_then(Value::as_str)
                .unwrap_or(arn)
                .to_string(),
        );
        ctx.insert("aws:PrincipalAccount".into(), account);
        ctx.insert("aws:RequestedRegion".into(), region);
        if kind == "user" {
            ctx.insert("aws:username".into(), name.to_string());
        }
        evaluate_documents(&docs, &req.action, req.resource.as_deref(), &ctx)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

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
}
