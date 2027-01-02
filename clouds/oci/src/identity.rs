//! OCI Identity records (compartments, users, groups, memberships, dynamic groups, policies)
//! and policy evaluation (DESIGN.md §9.3).
//!
//! Statements (see `statement`): verbs inspect < read < use < manage; locations `tenancy`,
//! `compartment <name>`, `compartment id <ocid>` (covering sub-compartments). `where` clauses and
//! dynamic-group matching rules are evaluated by `conditions` (request, target and tag
//! variables). A permission such as `BUCKET_UPDATE` maps to resource type `buckets` and the verb
//! its suffix needs. A matching `Deny` beats every `Allow`, and stays in force where MCLE cannot
//! judge it. A sandbox with no policies is treated as "IAM not modelled"; members of the
//! `Administrators` group are always allowed and no deny reaches them, as in OCI.

use crate::conditions;
use crate::statement::{self, Access, Action, Location, Statement, Subject};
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

/// `(resource type, verb rank)` needed for a permission such as `BUCKET_UPDATE`.
pub fn permission_needs(permission: &str) -> (String, u8) {
    // `FILE_SYSTEM_CREATE_SNAPSHOT` and the export permissions are still about file systems.
    let (noun, op) = match permission.strip_prefix("FILE_SYSTEM_") {
        Some(op) if op.contains('_') => ("FILE_SYSTEM", op),
        _ => permission.rsplit_once('_').unwrap_or((permission, "")),
    };
    let rank = match op {
        // The verb tables of the policy reference give these to `use`.
        _ if matches!(
            permission,
            "LOG_CONTENT_PUSH" | "METRIC_WRITE" | "NOSQL_ROWS_INSERT"
        ) =>
        {
            3
        }
        _ if permission.starts_with("RETENTION_RULE_") => 4,
        _ if permission == "OBJECT_RESTORE" => 3,
        "INSPECT" => 1,
        "READ" => 2,
        "UPDATE" | "OVERWRITE" | "USE" | "ATTACH" | "DETACH" => 3,
        "APPLY" if permission == "CERTIFICATE_AUTHORITY_APPLY" => 3,
        _ => 4,
    };
    let ty = match noun {
        "POLICY" => "policies".to_string(),
        // A user's credentials are managed with the user.
        n if n.starts_with("USER_") => "users".to_string(),
        // Retention rules are managed with the bucket.
        "RETENTION_RULE" => "buckets".to_string(),
        // Pre-authenticated requests are managed with the bucket.
        "PAR" => "buckets".to_string(),
        "OBJECTSTORAGE_NAMESPACE" => "objectstorage-namespaces".to_string(),
        // Issuing from an authority takes a permission of its delegates resource type.
        _ if permission == "CERTIFICATE_AUTHORITY_APPLY" => {
            "certificate-authority-delegates".to_string()
        }
        "DATAFLOW_APPLICATION" => "dataflow-application".to_string(),
        "DATAFLOW_RUN" => "dataflow-run".to_string(),
        "SERVICE_CONNECTOR" => "serviceconnectors".to_string(),
        "CERTIFICATE" => "leaf-certificates".to_string(),
        "CERTIFICATE_VERSION" => "leaf-certificate-versions".to_string(),
        "CERTIFICATE_BUNDLE" => "leaf-certificate-bundles".to_string(),
        "CERTIFICATE_AUTHORITY" => "certificate-authorities".to_string(),
        // OCI's resource types whose names are not the noun made plural.
        "LOG_CONTENT" => "log-content".to_string(),
        "NOSQL_ROWS" => "nosql-rows".to_string(),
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
            "opensearch-family" => ty.starts_with("opensearch-"),
            "dataflow-family" => ty.starts_with("dataflow-"),
            "leaf-certificate-family" => ty.starts_with("leaf-certificate") || ty == "cabundles",
            "certificate-authority-family" => {
                ty.starts_with("certificate-authorit")
                    || ty.starts_with("leaf-certificate")
                    || ty == "cabundles"
            }
            "redis-family" => ty.starts_with("redis-") || ty.starts_with("oci-cache-"),
            "file-family" => matches!(ty, "file-systems" | "mount-targets" | "export-sets"),
            "object-family" => matches!(
                ty,
                "buckets" | "objects" | "objectstorage-namespaces" | "objectstorage-work-requests"
            ),
            "secret-family" => matches!(ty, "secrets" | "secret-bundles"),
            // OCI names these resource types in the singular.
            "generative-ai-family" => ty.starts_with("generative-ai-"),
            "generative-ai-chat" => ty == "generative-ai-chats",
            "generative-ai-text-embedding" => ty == "generative-ai-text-embeddings",
            "vault-family" | "key-family" => matches!(ty, "vaults" | "keys" | "key-delegate"),
            "virtual-network-family" => {
                ty.starts_with("vcn") || ty.starts_with("subnet") || ty.contains("security")
            }
            "volume-family" => ty.starts_with("volume") || ty == "boot-volume-backups",
            "instance-family" => ty.starts_with("instance") || ty == "volume-attachments",
            "compute-container-family" => ty.starts_with("compute-container"),
            _ => false,
        }
}

/// Types that live in the tenancy, whose records name no compartment.
const TENANCY_TYPES: &[&str] = &[
    "users",
    "groups",
    "compartments",
    "policies",
    "dynamic-groups",
    "group-memberships",
    "tenancys",
    "tag-namespaces",
    "availability-domains",
    "fault-domains",
];

/// Whether a deny on `resource` reaches permissions of type `ty`. It errs towards reaching: the
/// type MCLE reads off a permission is not always OCI's name for it, and the members of a
/// family MCLE does not know cannot be told.
fn deny_reaches(resource: &str, ty: &str) -> bool {
    if family_contains(resource, ty) {
        return true;
    }
    let has = |parts: &[&str]| parts.iter().any(|p| ty.contains(p));
    match resource {
        "object-family" | "secret-family" | "vault-family" | "key-family" => false,
        "virtual-network-family" => {
            !ty.starts_with("api-")
                && has(&[
                    "route-table",
                    "gateway",
                    "drg",
                    "vnic",
                    "private-ip",
                    "public-ip",
                    "ipv6",
                    "dhcp",
                    "peering",
                ])
        }
        "instance-family" => has(&["volume-attachment", "vnic-attachment"]),
        "volume-family" => has(&["volume"]),
        "cluster-family" => ty.starts_with("cluster"),
        "functions-family" => ty.starts_with("fn"),
        "database-family" | "autonomous-database-family" => has(&["database"]),
        "dns" => ty.starts_with("dns"),
        "mysql-family" => ty.starts_with("mysql"),
        "opensearch-family" => ty.starts_with("opensearch"),
        "dataflow-family" => ty.starts_with("dataflow"),
        "leaf-certificate-family" => has(&["leaf-certificate", "cabundle"]),
        "certificate-authority-family" => has(&["certificate", "cabundle"]),
        "redis-family" => has(&["redis", "oci-cache"]),
        "file-family" => has(&["file-system", "mount-target", "export-set"]),
        "logging-family" => ty.starts_with("log"),
        family if family.ends_with("-family") => true,
        one => {
            let plain = |t: &str| t.replace('-', "").trim_end_matches('s').to_string();
            let named = match one {
                "repos" => "repositorys",
                "cloudevents-rules" => "cloud-events-rules",
                "dhcp-options" => "dhcps",
                "fn-invocation" => "fns",
                "nosql-rows" => "nosql-rowss",
                "nosql-indexes" => "nosql-indexs",
                "volume-backup-policies" => "volume-backup-policys",
                "tenancies" => "tenancys",
                other => other,
            };
            // Some permissions MCLE reads as types of their own belong to these.
            plain(named) == plain(ty)
                || matches!(
                    (one, ty),
                    ("instances", "instance-powers")
                        | ("secrets", "secret-versions")
                        | (
                            "network-security-groups",
                            "network-security-group-update-securitys"
                        )
                )
        }
    }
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

/// `target.<type>.id` and `.name` of the thing of that type the request's path names.
fn target_variable(t: &Target, name: &str) -> Option<Vec<String>> {
    let (kind, field) = name.strip_prefix("target.")?.rsplit_once('.')?;
    // The type an OCID carries is not always the variable's.
    let ocid_type = match kind {
        "secret" => "vaultsecret",
        "function" => "fnfunc",
        "fn-app" => "fnapp",
        k => k,
    };
    // A request on a log names the log; its group is on the log's record.
    if kind == "loggroup" && field == "id" {
        let group = t.records.iter().find_map(|(_, r)| r["logGroupId"].as_str());
        if let Some(group) = group {
            return Some(vec![group.to_string()]);
        }
    }
    let prefix = format!("ocid1.{ocid_type}.");
    let id = t.segments.iter().find(|s| s.starts_with(&prefix))?;
    match field {
        "id" => Some(vec![id.clone()]),
        "name" => {
            let (_, r) = t.records.iter().find(|(i, _)| i == id)?;
            let name = ["name", "displayName", "secretName"]
                .iter()
                .find_map(|k| r[*k].as_str())?;
            Some(vec![name.to_string()])
        }
        _ => None,
    }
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

/// What a request names: the OCIDs and names along its path, and the record of the outermost
/// one that says which compartment it is in.
struct Target {
    segments: Vec<String>,
    records: Vec<(String, Value)>,
    compartment: Option<String>,
}

impl OciEvaluator {
    fn target_of(&self, sb: &SandboxId, req: &AuthzRequest) -> Option<Target> {
        let resource = req.resource.as_deref()?;
        if resource.is_empty()
            || matches!(&req.scope, Scope::Oci { .. } if resource == req.scope.to_string())
        {
            return None;
        }
        let os = req.context.get("mcle:service").map(String::as_str) == Some("objectstorage");
        // An object name may itself contain slashes.
        let segments: Vec<String> = resource
            .splitn(if os { 3 } else { usize::MAX }, '/')
            .map(str::to_string)
            .collect();
        let crud = CrudEngine::new(&self.host);
        let by_id = |id: &str| {
            crud.list_all_with_id_prefix(sb, id)
                .into_iter()
                .find(|x| x.id == id)
                .map(|x| x.body)
        };
        let mut records: Vec<(String, Value)> = Vec::new();
        if os {
            // `{namespace}/{bucket}[/{object}]`. Other clouds keep buckets in the same engine,
            // and a name that leads to two compartments places the request in neither.
            let (namespace, bucket) = match segments.as_slice() {
                [namespace, bucket, ..] => (Some(namespace.as_str()), bucket),
                _ => (None, segments.first()?),
            };
            let mut found = crud.list(sb, "bucket", "").into_iter().filter(|x| {
                x.name == *bucket
                    && x.body["compartmentId"].is_string()
                    && namespace.is_none_or(|n| x.body["namespace"] == n)
            });
            if let Some(first) = found.next() {
                if found.all(|x| x.body["compartmentId"] == first.body["compartmentId"]) {
                    records.push((bucket.clone(), first.body));
                }
            }
        }
        for id in segments.iter().filter(|s| s.starts_with("ocid1.")) {
            if let Some(body) = by_id(id) {
                records.push((id.clone(), body));
            }
        }
        let requested = match &req.scope {
            Scope::Oci { compartment, .. } => compartment.clone(),
            _ => String::new(),
        };
        // A few APIs take a name where others take an OCID; find what the service would.
        let mut by_name = None;
        if records.is_empty() {
            let name = segments.first()?;
            match req.context.get("mcle:service").map(String::as_str) {
                // Table names are looked up in the compartment the request names.
                Some("nosql") if !name.starts_with("ocid1.") => by_name = Some(requested),
                Some("dns") if !name.starts_with("ocid1.") => {
                    let name = name.trim_end_matches('.');
                    if let Some(z) = crud
                        .list_all_with_id_prefix(sb, "ocid1.dns-zone.")
                        .into_iter()
                        .find(|z| z.body["name"] == name)
                    {
                        records.push((z.id.clone(), z.body));
                    }
                }
                _ => {}
            }
        }
        let compartment = segments
            .iter()
            .find(|s| s.starts_with("ocid1.compartment.") || s.starts_with("ocid1.tenancy."))
            .cloned()
            .or_else(|| {
                records
                    .iter()
                    .find_map(|(_, r)| r["compartmentId"].as_str().map(str::to_string))
            })
            .or(by_name);
        Some(Target {
            segments,
            records,
            compartment,
        })
    }

    /// The compartment `location` of a policy attached to `at` names: `a:b:c` is a path of child
    /// names from there, and `at`'s own name is itself.
    fn named(&self, comps: &[Value], at: &str, path: &str) -> Option<String> {
        let mut parts = path.split(':').map(str::trim);
        let first = parts.next()?;
        let child = |of: &str, name: &str| {
            comps
                .iter()
                .find(|c| s(c, "compartmentId") == of && s(c, "name").eq_ignore_ascii_case(name))
                .map(|c| s(c, "id"))
        };
        let mut cur = child(at, first).or_else(|| {
            comps
                .iter()
                .any(|c| s(c, "id") == at && s(c, "name").eq_ignore_ascii_case(first))
                .then(|| at.to_string())
        })?;
        for name in parts {
            cur = child(&cur, name)?;
        }
        Some(cur)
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
        // Search needs no policy of its own: what it finds is what the caller may list.
        if req.action == "RESOURCE_SEARCH" {
            return Decision::Allow {
                matched: vec!["OCI Search needs no permission".into()],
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
        // Only instances and resources join dynamic groups. A rule MCLE cannot judge leaves
        // one out of an allow and in a deny.
        let dynamic: Vec<(Value, Option<bool>)> = match req.principal.kind.as_str() {
            "instance" | "resource" => all(&self.host, &sb, "dynamicGroup")
                .into_iter()
                .map(|d| {
                    let joined = conditions::judge(&s(&d, "matchingRule"), &pvars);
                    (d, joined)
                })
                .collect(),
            _ => Vec::new(),
        };
        let requested = match &req.scope {
            Scope::Oci { compartment, .. } => compartment.clone(),
            _ => String::new(),
        };
        // A resource is judged where it is, whatever the request says. Lists and creates name
        // no resource, so theirs is the one asked for; one MCLE cannot place is left to the
        // tenancy's own policies.
        let target = self.target_of(&sb, req);
        let compartment = match &target {
            None => requested,
            Some(t) => t.compartment.clone().unwrap_or_default(),
        };
        let ancestry = self.ancestry(&sb, &compartment);
        let (ty, need) = permission_needs(&req.action);
        let comps = all(&self.host, &sb, "compartment");
        let own = comps.iter().find(|c| s(c, "id") == compartment).cloned();
        let my_groups: Vec<Value> = groups
            .iter()
            .filter(|g| member_of.contains(&s(g, "id")))
            .cloned()
            .collect();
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
                "target.bucket.name" if service == "objectstorage" => target
                    .as_ref()
                    .and_then(|t| t.segments.get(1))
                    .map(|b| vec![b.clone()]),
                // Row and table requests may name the table rather than give its OCID.
                "target.nosql-table.name" if service == "nosql" => target
                    .as_ref()
                    .and_then(|t| t.segments.first())
                    .filter(|n| !n.starts_with("ocid1."))
                    .map(|n| vec![n.clone()]),
                "target.object.name" if service == "objectstorage" => target
                    .as_ref()
                    .and_then(|t| t.segments.get(2))
                    .map(|o| vec![o.clone()]),
                _ => {
                    if let Some(k) = n.strip_prefix("target.resource.compartment.tag.") {
                        tag_lookup(own.as_slice(), k)
                    } else if let Some(k) = n.strip_prefix("target.resource.tag.") {
                        let bodies: Vec<Value> = target
                            .iter()
                            .flat_map(|t| t.records.iter().map(|(_, r)| r.clone()))
                            .take(1)
                            .collect();
                        tag_lookup(&bodies, k)
                    } else if let Some(k) = n.strip_prefix("request.principal.group.tag.") {
                        tag_lookup(&my_groups, k)
                    } else {
                        target.as_ref().and_then(|t| target_variable(t, n))
                    }
                }
            }
        };
        // A tag the known resource or group does not carry is known to be absent.
        let absent_is_empty = |n: &str| -> Option<Vec<String>> {
            wvars(n).or_else(|| {
                let known = if n.starts_with("target.resource.compartment.tag.") {
                    own.is_some()
                } else if n.starts_with("target.resource.tag.") {
                    target.as_ref().is_some_and(|t| !t.records.is_empty())
                } else {
                    n.starts_with("request.principal.group.tag.")
                };
                known.then(Vec::new)
            })
        };
        // A resource MCLE cannot place may be in any compartment a deny names.
        let unplaced = target.as_ref().is_some_and(|t| t.compartment.is_none())
            && !TENANCY_TYPES.contains(&ty.as_str());
        let statements: Vec<(&Value, &str, Access)> = policies
            .iter()
            .flat_map(|p| {
                p.get("statements")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter_map(move |raw| match statement::parse(raw) {
                        Ok(Statement::Access(a)) => Some((p, raw, a)),
                        _ => None,
                    })
            })
            .collect();
        let applies = |policy: &Value, st: &Access| {
            let deny = st.deny;
            let joined = |wanted: &dyn Fn(&Value) -> bool| {
                dynamic
                    .iter()
                    .any(|(d, j)| wanted(d) && (*j == Some(true) || (deny && j.is_none())))
            };
            let who = st.subjects.iter().any(|subject| match subject {
                Subject::AnyUser => true,
                Subject::AnyGroup => !member_of.is_empty() || joined(&|_| true),
                Subject::Group(n) => group_names.iter().any(|g| g.eq_ignore_ascii_case(n)),
                Subject::GroupId(id) => member_of.contains(id),
                Subject::DynamicGroup(n) => joined(&|d| s(d, "name").eq_ignore_ascii_case(n)),
                Subject::DynamicGroupId(id) => joined(&|d| s(d, "id") == *id),
                Subject::Nobody => false,
            });
            let covers = match &st.action {
                Action::Permissions(all) => all.iter().any(|p| p.eq_ignore_ascii_case(&req.action)),
                // Denying a verb leaves the verbs below it; granting one includes them.
                Action::Verb { rank, resource } if deny => {
                    need >= *rank && deny_reaches(resource, &ty)
                }
                Action::Verb { rank, resource } => *rank >= need && family_contains(resource, &ty),
            };
            if !who || !covers {
                return false;
            }
            // A policy reaches only the compartment it is attached to and those below.
            let attached = s(policy, "compartmentId");
            let tenancy_wide = attached.is_empty() || attached.starts_with("ocid1.tenancy.");
            let within = |id: &String| ancestry.contains(id) || (deny && unplaced);
            let there = (tenancy_wide || within(&attached))
                && match &st.location {
                    Location::Tenancy => true,
                    Location::CompartmentId(id) => within(id),
                    Location::Compartment(n) => self
                        .named(&comps, &attached, n)
                        .is_some_and(|id| within(&id)),
                };
            there
                && st.condition.as_deref().is_none_or(|c| {
                    if deny {
                        conditions::judge(c, &absent_is_empty) != Some(false)
                    } else {
                        conditions::evaluate(c, &wvars)
                    }
                })
        };
        let described = |(p, raw, _): &(&Value, &str, Access)| format!("{}: {raw}", s(p, "name"));
        if let Some(denied) = statements
            .iter()
            .find(|(p, _, st)| st.deny && applies(p, st))
        {
            return Decision::Deny {
                reason: format!("explicit deny of {} by a policy statement", req.action),
                matched: vec![described(denied)],
            };
        }
        let matched: Vec<String> = statements
            .iter()
            .filter(|(p, _, st)| !st.deny && applies(p, st))
            .map(described)
            .collect();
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
    fn permissions_and_families() {
        assert_eq!(permission_needs("BUCKET_UPDATE"), ("buckets".into(), 3));
        assert_eq!(
            permission_needs("OBJECTSTORAGE_NAMESPACE_READ"),
            ("objectstorage-namespaces".into(), 2)
        );
        assert!(
            family_contains("object-family", "objects") && !family_contains("buckets", "objects")
        );
        for (resource, ty, reached) in [
            ("instances", "instance-powers", true),
            ("repos", "repositorys", true),
            ("fn-app", "fn-apps", true),
            ("virtual-network-family", "route-tables", true),
            ("virtual-network-family", "api-gateways", false),
            ("buckets", "objects", false),
            ("file-systems", "vcns", false),
            ("no-such-family", "vcns", true),
        ] {
            assert_eq!(deny_reaches(resource, ty), reached, "{resource} {ty}");
        }
    }
}
