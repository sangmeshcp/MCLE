//! OCI Identity records (compartments, users, groups, memberships, dynamic groups, policies)
//! and policy evaluation (DESIGN.md §9.3).
//!
//! Statements: `Allow <subject> to <verb> <resource-type> in <location> [where …]` with subjects
//! `group <name>`, `group id <ocid>`, `dynamic-group <name>`, `any-user`; verbs
//! inspect < read < use < manage; locations `tenancy`, `compartment <name>`,
//! `compartment id <ocid>` (covering sub-compartments). `where` clauses are not evaluated (the
//! statement applies). A permission such as `BUCKET_UPDATE` maps to resource type `buckets` and the
//! verb its suffix needs. A sandbox with no policies is treated as "IAM not modelled"; members of
//! the `Administrators` group are always allowed, as in a new tenancy.

use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CloudId, Decision, Host, PolicySet, SandboxId, Scope, Store,
};
use serde_json::Value;

pub const NS: &str = "oci-identity";

pub fn store(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), NS)
}

/// Records of `kind` (`user`, `group`, …) in sandbox `sb`.
pub fn all(host: &Host, sb: &SandboxId, kind: &str) -> Vec<Value> {
    store(host)
        .list(sb, &format!("{kind}/"))
        .into_iter()
        .map(|(_, v)| v)
        .collect()
}

fn verb_rank(v: &str) -> Option<u8> {
    Some(match v.to_ascii_lowercase().as_str() {
        "inspect" => 1,
        "read" => 2,
        "use" => 3,
        "manage" => 4,
        _ => return None,
    })
}

/// `(resource type, verb rank)` needed for a permission such as `BUCKET_UPDATE`.
pub fn permission_needs(permission: &str) -> (String, u8) {
    let (noun, op) = permission.rsplit_once('_').unwrap_or((permission, ""));
    let rank = match op {
        "INSPECT" => 1,
        "READ" => 2,
        "UPDATE" | "OVERWRITE" | "USE" | "ATTACH" | "DETACH" => 3,
        _ => 4,
    };
    let ty = match noun {
        "POLICY" => "policies".to_string(),
        "OBJECTSTORAGE_NAMESPACE" => "objectstorage-namespaces".to_string(),
        n => format!("{}s", n.to_ascii_lowercase().replace('_', "-")),
    };
    (ty, rank)
}

fn family_contains(family: &str, ty: &str) -> bool {
    family.eq_ignore_ascii_case(ty)
        || family == "all-resources"
        || match family {
            "object-family" => matches!(ty, "buckets" | "objects" | "objectstorage-namespaces"),
            "secret-family" => matches!(ty, "secrets" | "secret-bundles"),
            "vault-family" | "key-family" => matches!(ty, "vaults" | "keys" | "key-delegate"),
            "virtual-network-family" => {
                ty.starts_with("vcn") || ty.starts_with("subnet") || ty.contains("security")
            }
            "instance-family" => ty.starts_with("instance") || ty == "volume-attachments",
            _ => false,
        }
}

#[derive(Debug, PartialEq)]
pub struct Statement {
    pub subject: Subject,
    pub verb: u8,
    pub resource: String,
    pub location: Location,
}

#[derive(Debug, PartialEq)]
pub enum Subject {
    Group(String),
    GroupId(String),
    DynamicGroup(String),
    AnyUser,
}

#[derive(Debug, PartialEq)]
pub enum Location {
    Tenancy,
    Compartment(String),
    CompartmentId(String),
}

/// Parses one `Allow …` statement; `None` for anything else (including `Endorse`/`Admit`).
pub fn parse(stmt: &str) -> Option<Statement> {
    let words: Vec<&str> = stmt.split_whitespace().collect();
    let lower: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
    if lower.first()? != "allow" {
        return None;
    }
    let to = lower.iter().position(|w| w == "to")?;
    let subject = match (lower.get(1)?.as_str(), lower.get(2).map(String::as_str)) {
        ("any-user", _) => Subject::AnyUser,
        ("group", Some("id")) => Subject::GroupId(words.get(3)?.to_string()),
        ("group", _) => {
            Subject::Group(words[2..to].join(" ").trim_matches(['\'', '"']).to_string())
        }
        ("dynamic-group", _) => {
            Subject::DynamicGroup(words[2..to].join(" ").trim_matches(['\'', '"']).to_string())
        }
        _ => return None,
    };
    let verb = verb_rank(words.get(to + 1)?)?;
    let resource = lower.get(to + 2)?.clone();
    let in_at = lower.iter().position(|w| w == "in")?;
    let end = lower
        .iter()
        .position(|w| w == "where")
        .unwrap_or(words.len());
    let location = match lower.get(in_at + 1)?.as_str() {
        "tenancy" => Location::Tenancy,
        "compartment" if lower.get(in_at + 2).map(String::as_str) == Some("id") => {
            Location::CompartmentId(words.get(in_at + 3)?.to_string())
        }
        "compartment" => Location::Compartment(
            words[in_at + 2..end]
                .join(" ")
                .trim_matches(['\'', '"'])
                .to_string(),
        ),
        _ => return None,
    };
    Some(Statement {
        subject,
        verb,
        resource,
        location,
    })
}

pub struct OciEvaluator {
    host: Host,
}

impl OciEvaluator {
    pub fn new(host: &Host) -> Self {
        OciEvaluator { host: host.clone() }
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

impl OciEvaluator {
    /// `compartment` and its ancestors (OCIDs), ending at the tenancy.
    fn ancestry(&self, sb: &SandboxId, compartment: &str) -> Vec<String> {
        let comps = all(&self.host, sb, "compartment");
        let mut out = vec![compartment.to_string()];
        let mut cur = compartment.to_string();
        while let Some(c) = comps.iter().find(|c| s(c, "id") == cur) {
            cur = s(c, "compartmentId");
            if out.contains(&cur) {
                break;
            }
            out.push(cur.clone());
        }
        out
    }
}

impl AuthzEvaluator for OciEvaluator {
    fn cloud(&self) -> CloudId {
        CloudId::OCI
    }

    fn evaluate(&self, req: &AuthzRequest, _policies: &PolicySet) -> Decision {
        let sb = SandboxId(
            req.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        let policies = all(&self.host, &sb, "policy");
        if policies.is_empty() {
            return Decision::Allow {
                matched: vec!["no policies (IAM not modelled)".into()],
            };
        }
        let principal = req.principal.id.as_str();
        let groups: Vec<Value> = all(&self.host, &sb, "group");
        let member_of: Vec<String> = all(&self.host, &sb, "membership")
            .into_iter()
            .filter(|m| s(m, "userId") == principal)
            .map(|m| s(&m, "groupId"))
            .collect();
        let group_names: Vec<String> = groups
            .iter()
            .filter(|g| member_of.contains(&s(g, "id")))
            .map(|g| s(g, "name"))
            .collect();
        if group_names
            .iter()
            .any(|g| g.eq_ignore_ascii_case("Administrators"))
        {
            return Decision::Allow {
                matched: vec!["group Administrators".into()],
            };
        }
        let dynamic: Vec<String> = all(&self.host, &sb, "dynamicGroup")
            .into_iter()
            .filter(|d| {
                let rule = s(d, "matchingRule");
                !principal.is_empty() && rule.contains(principal)
            })
            .map(|d| s(&d, "name"))
            .collect();
        let compartment = match &req.scope {
            Scope::Oci { compartment, .. } => compartment.clone(),
            _ => String::new(),
        };
        let ancestry = self.ancestry(&sb, &compartment);
        let names: Vec<String> = all(&self.host, &sb, "compartment")
            .into_iter()
            .filter(|c| ancestry.contains(&s(c, "id")))
            .map(|c| s(&c, "name"))
            .collect();
        let (ty, need) = permission_needs(&req.action);
        let mut matched = Vec::new();
        for p in &policies {
            for raw in p
                .get("statements")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let Some(st) = parse(raw) else { continue };
                let who = match &st.subject {
                    Subject::AnyUser => true,
                    Subject::Group(n) => group_names.iter().any(|g| g.eq_ignore_ascii_case(n)),
                    Subject::GroupId(id) => member_of.contains(id),
                    Subject::DynamicGroup(n) => dynamic.iter().any(|g| g.eq_ignore_ascii_case(n)),
                };
                let whre = match &st.location {
                    Location::Tenancy => true,
                    Location::CompartmentId(id) => ancestry.contains(id),
                    Location::Compartment(n) => names.iter().any(|c| c.eq_ignore_ascii_case(n)),
                };
                if who && whre && st.verb >= need && family_contains(&st.resource, &ty) {
                    matched.push(format!("{}: {raw}", s(p, "name")));
                }
            }
        }
        if matched.is_empty() {
            Decision::Deny {
                reason: format!("no policy grants {} ({ty}) in {compartment}", req.action),
                matched,
            }
        } else {
            Decision::Allow { matched }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_statements_and_permissions() {
        assert_eq!(
            parse("Allow group Devs to manage object-family in compartment app where request.region = 'iad'").unwrap(),
            Statement { subject: Subject::Group("Devs".into()), verb: 4, resource: "object-family".into(), location: Location::Compartment("app".into()) }
        );
        assert_eq!(
            parse("allow any-user to read buckets in tenancy")
                .unwrap()
                .location,
            Location::Tenancy
        );
        assert_eq!(parse("Allow group id ocid1.group.oc1..g to use secrets in compartment id ocid1.compartment.oc1..c").unwrap().subject, Subject::GroupId("ocid1.group.oc1..g".into()));
        assert!(parse("Endorse group X to manage all-resources in tenancy foo").is_none());
        assert_eq!(permission_needs("BUCKET_UPDATE"), ("buckets".into(), 3));
        assert_eq!(
            permission_needs("OBJECTSTORAGE_NAMESPACE_READ"),
            ("objectstorage-namespaces".into(), 2)
        );
        assert!(
            family_contains("object-family", "objects") && !family_contains("buckets", "objects")
        );
    }
}
