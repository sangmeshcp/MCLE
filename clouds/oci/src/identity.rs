//! OCI Identity records (compartments, users, groups, memberships, dynamic groups, policies)
//! and policy evaluation (DESIGN.md §9.3).
//!
//! Statements: `Allow <subject> to <verb> <resource-type> in <location> [where …]` with subjects
//! `group <name>`, `group id <ocid>`, `dynamic-group <name>`, `any-user`; verbs
//! inspect < read < use < manage; locations `tenancy`, `compartment <name>`,
//! `compartment id <ocid>` (covering sub-compartments). `where` clauses and dynamic-group
//! matching rules are evaluated by `conditions` (request, target and tag variables; see
//! `OciEvaluator::vars`). A permission such as `BUCKET_UPDATE` maps to resource type `buckets` and
//! the verb its suffix needs. A sandbox with no policies is treated as "IAM not modelled"; members of
//! the `Administrators` group are always allowed, as in a new tenancy.

use crate::conditions;
use mcle_engine_crud::CrudEngine;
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
            "email-family" => {
                matches!(ty, "approved-senders" | "email-domains" | "suppressions")
            }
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
    /// The `where` clause, if any.
    pub condition: Option<String>,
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
    let condition = (end < words.len()).then(|| words[end + 1..].join(" "));
    Some(Statement {
        subject,
        verb,
        resource,
        location,
        condition,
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

/// `{ns}.{key}` → value for every defined tag on `body`.
fn defined_tags(body: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (ns, keys) in body["definedTags"].as_object().into_iter().flatten() {
        for (k, v) in keys.as_object().into_iter().flatten() {
            let v = v
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string());
            out.push((format!("{ns}.{k}").to_ascii_lowercase(), v));
        }
    }
    out
}

fn tag_lookup(bodies: &[Value], key: &str) -> Option<Vec<String>> {
    let vals: Vec<String> = bodies
        .iter()
        .flat_map(defined_tags)
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v)
        .collect();
    (!vals.is_empty()).then_some(vals)
}

/// OCI region key (`iad`) for a region identifier.
fn region_key(region: &str) -> &str {
    match region {
        "us-ashburn-1" => "iad",
        "us-phoenix-1" => "phx",
        "us-sanjose-1" => "sjc",
        "us-chicago-1" => "ord",
        "ca-toronto-1" => "yyz",
        "eu-frankfurt-1" => "fra",
        "eu-amsterdam-1" => "ams",
        "uk-london-1" => "lhr",
        "ap-tokyo-1" => "nrt",
        "ap-mumbai-1" => "bom",
        "ap-sydney-1" => "syd",
        _ => region,
    }
}

impl OciEvaluator {
    /// The crud record a request targets: by OCID, or an Object Storage bucket by name.
    fn target_record(&self, sb: &SandboxId, req: &AuthzRequest) -> Option<Value> {
        let r = req.resource.as_deref()?;
        let crud = CrudEngine::new(&self.host);
        if r.starts_with("ocid1.") {
            return crud
                .list_all_with_id_prefix(sb, r)
                .into_iter()
                .find(|x| x.id == r)
                .map(|x| x.body);
        }
        crud.list(sb, "bucket", "")
            .into_iter()
            .find(|x| x.name == r)
            .map(|x| x.body)
    }

    /// Variables a matching rule sees for the calling instance or resource principal.
    fn principal_vars(
        &self,
        sb: &SandboxId,
        req: &AuthzRequest,
        name: &str,
    ) -> Option<Vec<String>> {
        let p = &req.principal;
        let claim = |k: &str| p.claims.get(k).and_then(Value::as_str).map(str::to_string);
        let compartment = claim("res_compartment").or_else(|| claim("opc-compartment"));
        let one = |v: Option<String>| v.map(|v| vec![v]);
        match (p.kind.as_str(), name) {
            ("instance", "instance.id") | ("resource", "resource.id") => one(Some(p.id.clone())),
            ("instance", "instance.compartment.id") | ("resource", "resource.compartment.id") => {
                one(compartment)
            }
            ("resource", "resource.type") => one(claim("res_type").or_else(|| {
                p.id.strip_prefix("ocid1.")?
                    .split('.')
                    .next()
                    .map(str::to_string)
            })),
            ("instance" | "resource", n) => {
                let key = n.strip_prefix("tag.")?.strip_suffix(".value")?;
                let rec = CrudEngine::new(&self.host)
                    .list_all_with_id_prefix(sb, &p.id)
                    .into_iter()
                    .find(|x| x.id == p.id)?;
                tag_lookup(&[rec.body], key)
            }
            _ => None,
        }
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
        let pvars = |n: &str| self.principal_vars(&sb, req, n);
        let dynamic: Vec<String> = all(&self.host, &sb, "dynamicGroup")
            .into_iter()
            .filter(|d| conditions::evaluate(&s(d, "matchingRule"), &pvars))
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
        let comps = all(&self.host, &sb, "compartment");
        let own = comps.iter().find(|c| s(c, "id") == compartment).cloned();
        let my_groups: Vec<Value> = groups
            .iter()
            .filter(|g| member_of.contains(&s(g, "id")))
            .cloned()
            .collect();
        let target = self.target_record(&sb, req);
        let region = match &req.scope {
            Scope::Oci { region, .. } => region.clone(),
            _ => String::new(),
        };
        let service = req.context.get("mcle:service").cloned().unwrap_or_default();
        let wvars = |n: &str| -> Option<Vec<String>> {
            let one = |v: String| Some(vec![v]);
            match n {
                "request.permission" => one(req.action.clone()),
                "request.principal.id" => one(principal.to_string()),
                "request.principal.type" => one(req.principal.kind.clone()),
                "request.user.id" if req.principal.kind == "user" => one(principal.to_string()),
                "request.groups.id" => Some(member_of.clone()),
                "request.region" => Some(vec![region_key(&region).to_string(), region.clone()]),
                "target.compartment.id" => one(compartment.clone()),
                "target.compartment.name" => own.as_ref().map(|c| vec![s(c, "name")]),
                "target.bucket.name" if service == "objectstorage" => req
                    .resource
                    .clone()
                    .filter(|r| !r.starts_with("ocid1.") && !r.contains(':'))
                    .map(|r| vec![r]),
                _ => {
                    if let Some(k) = n.strip_prefix("target.resource.compartment.tag.") {
                        tag_lookup(own.as_slice(), k)
                    } else if let Some(k) = n.strip_prefix("target.resource.tag.") {
                        tag_lookup(target.as_slice(), k)
                    } else if let Some(k) = n.strip_prefix("request.principal.group.tag.") {
                        tag_lookup(&my_groups, k)
                    } else {
                        None
                    }
                }
            }
        };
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
                let cond = st
                    .condition
                    .as_deref()
                    .is_none_or(|c| conditions::evaluate(c, &wvars));
                if who && whre && cond && st.verb >= need && family_contains(&st.resource, &ty) {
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
            Statement { subject: Subject::Group("Devs".into()), verb: 4, resource: "object-family".into(), location: Location::Compartment("app".into()), condition: Some("request.region = 'iad'".into()) }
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
