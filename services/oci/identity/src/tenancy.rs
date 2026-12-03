//! Tenancy lookups (regions, availability and fault domains) and tag namespaces with their tags.

use crate::{not_found, Identity};
use mcle_cloud_oci::{identity, DEFAULT_REGION};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, Scope};
use serde_json::{json, Map, Value};
use time::format_description::well_known::Rfc3339;

const REGIONS: [(&str, &str); 6] = [
    ("IAD", "us-ashburn-1"),
    ("PHX", "us-phoenix-1"),
    ("FRA", "eu-frankfurt-1"),
    ("LHR", "uk-london-1"),
    ("NRT", "ap-tokyo-1"),
    ("YYZ", "ca-toronto-1"),
];

fn region(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Oci { region, .. } => region.clone(),
        _ => DEFAULT_REGION.into(),
    }
}

fn region_key(name: &str) -> &'static str {
    REGIONS
        .iter()
        .find(|(_, n)| *n == name)
        .map_or("IAD", |(k, _)| k)
}

/// `US-ASHBURN-AD-1` style names, under a fixed tenancy prefix.
fn availability_domains(ctx: &RequestContext, compartment: &str) -> Vec<Value> {
    let r = region(ctx);
    let stem = r
        .rsplit_once('-')
        .map_or(r.as_str(), |(s, _)| s)
        .to_ascii_uppercase();
    (1..=3)
        .map(|i| {
            json!({
                "id": format!("ocid1.availabilitydomain.oc1..{}{i}", "a".repeat(59)),
                "name": format!("Uocm:{stem}-AD-{i}"),
                "compartmentId": compartment,
            })
        })
        .collect()
}

fn conflict(msg: String) -> CloudError {
    CloudError::new(ErrorKind::Conflict, msg).with_code("Conflict")
}

fn work_request(id: &str) -> OpOutput {
    OpOutput::empty(202).with_header("opc-work-request-id", id)
}

impl Identity {
    fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    /// Tag definitions in a namespace, including deleted ones (OCI keeps those readable).
    fn all_tags(&self, ctx: &RequestContext, ns: &str) -> Vec<Value> {
        identity::all(&self.host, &ctx.sandbox, &format!("tag/{ns}"))
    }

    fn tags_in(&self, ctx: &RequestContext, ns: &str) -> Vec<Value> {
        self.all_tags(ctx, ns)
            .into_iter()
            .filter(|t| t["lifecycleState"] != "DELETED")
            .collect()
    }

    fn put_tag(&self, ctx: &RequestContext, v: &Value) -> Result<(), CloudError> {
        let key = format!(
            "tag/{}/{}",
            v["tagNamespaceId"].as_str().unwrap_or_default(),
            v["name"].as_str().unwrap_or_default()
        );
        identity::store(&self.host).put(&ctx.sandbox, &key, v)
    }

    fn tag(&self, ctx: &RequestContext, ns: &str, name: &str) -> Result<Value, CloudError> {
        identity::store(&self.host)
            .get(&ctx.sandbox, &format!("tag/{ns}/{name}"))
            .ok_or_else(|| not_found("tag", name))
    }

    fn merge(&self, mut current: Value, patch: &Value) -> Value {
        if let (Some(dst), Some(src)) = (current.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                if !v.is_null() {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        current
    }

    fn new_id(&self, ty: &str) -> String {
        format!("ocid1.{ty}.oc1..{}", self.host.ids.hex(60))
    }

    /// Operations outside the user/group/policy family; `None` for those.
    pub(crate) fn tenancy_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        Some(self.tenancy_op_inner(ctx, op, input)?.map(|v| match v {
            Reply::Json(v) => crate::one(v),
            Reply::Raw(o) => o,
        }))
    }

    fn tenancy_op_inner(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<Reply, CloudError>> {
        let tenancy = Self::tenancy(ctx);
        let list = |v: Vec<Value>| Ok(Reply::Raw(OpOutput::json(Value::Array(v))));
        let ns_id = input
            .param("tagNamespaceId")
            .unwrap_or_default()
            .to_string();
        Some(match op {
            "ListAvailabilityDomains" => list(availability_domains(
                ctx,
                input.query("compartmentId").unwrap_or(&tenancy),
            )),
            "ListFaultDomains" => {
                let ad = input.query("availabilityDomain").unwrap_or_default();
                let compartment = input.query("compartmentId").unwrap_or(&tenancy);
                list(
                    (1..=3)
                        .map(|i| {
                            json!({
                                "id": format!("ocid1.faultdomain.oc1..{}{i}", "f".repeat(59)),
                                "name": format!("FAULT-DOMAIN-{i}"),
                                "availabilityDomain": ad,
                                "compartmentId": compartment,
                            })
                        })
                        .collect(),
                )
            }
            "ListRegions" => list(
                REGIONS
                    .iter()
                    .map(|(k, n)| json!({"key": k, "name": n}))
                    .collect(),
            ),
            "ListRegionSubscriptions" => {
                let r = region(ctx);
                list(vec![json!({
                    "regionKey": region_key(&r),
                    "regionName": r,
                    "status": "READY",
                    "isHomeRegion": true,
                })])
            }
            "GetTenancy" => {
                let id = input.param("tenancyId").unwrap_or_default();
                if id != tenancy {
                    return Some(Err(not_found("tenancy", id)));
                }
                Ok(Reply::Json(json!({
                    "id": tenancy,
                    "name": "mcle",
                    "description": "MCLE tenancy",
                    "homeRegionKey": region_key(&region(ctx)),
                    "upiIdcsCompatibilityLayerEndpoint": Value::Null,
                    "freeformTags": {},
                    "definedTags": {},
                })))
            }
            "CreateTagNamespace" => {
                let mut b: Map<String, Value> = input.body.as_object().cloned().unwrap_or_default();
                let name = b
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if identity::all(&self.host, &ctx.sandbox, "tagNamespace")
                    .iter()
                    .any(|n| n["name"] == name.as_str() && n["lifecycleState"] != "DELETED")
                {
                    return Some(Err(conflict(format!(
                        "A tag namespace named '{name}' already exists."
                    ))));
                }
                b.insert("id".into(), json!(self.new_id("tagnamespace")));
                b.entry("compartmentId").or_insert(json!(tenancy));
                b.insert("isRetired".into(), json!(false));
                b.insert("lifecycleState".into(), json!("ACTIVE"));
                b.insert("timeCreated".into(), json!(self.now()));
                b.entry("freeformTags").or_insert(json!({}));
                b.entry("definedTags").or_insert(json!({}));
                let v = Value::Object(b);
                self.put(ctx, "tagNamespace", &v).map(|()| Reply::Json(v))
            }
            "ListTagNamespaces" => {
                let c = input.query("compartmentId").unwrap_or_default();
                list(
                    identity::all(&self.host, &ctx.sandbox, "tagNamespace")
                        .into_iter()
                        .filter(|n| n["compartmentId"] == c && n["lifecycleState"] != "DELETED")
                        .collect(),
                )
            }
            "GetTagNamespace" => self.get(ctx, "tagNamespace", &ns_id).map(Reply::Json),
            "UpdateTagNamespace" => self.get(ctx, "tagNamespace", &ns_id).and_then(|cur| {
                let v = self.merge(cur, &input.body);
                for mut t in self.tags_in(ctx, &ns_id) {
                    if v["isRetired"] == true {
                        t["isRetired"] = json!(true);
                        self.put_tag(ctx, &t)?;
                    }
                }
                self.put(ctx, "tagNamespace", &v).map(|()| Reply::Json(v))
            }),
            "DeleteTagNamespace" | "CascadeDeleteTagNamespace" => {
                self.get(ctx, "tagNamespace", &ns_id).and_then(|ns| {
                    let tags = self.all_tags(ctx, &ns_id);
                    if op == "DeleteTagNamespace"
                        && tags.iter().any(|t| t["lifecycleState"] != "DELETED")
                    {
                        return Err(conflict(
                            "Only an empty tag namespace can be deleted.".into(),
                        ));
                    }
                    for mut t in tags {
                        t["lifecycleState"] = json!("DELETED");
                        self.put_tag(ctx, &t)?;
                    }
                    let mut ns = ns;
                    ns["lifecycleState"] = json!("DELETED");
                    self.put(ctx, "tagNamespace", &ns)?;
                    Ok(Reply::Raw(if op == "DeleteTagNamespace" {
                        OpOutput::empty(204)
                    } else {
                        work_request(&self.new_id("taggingworkrequest"))
                    }))
                })
            }
            "CreateTag" => self.get(ctx, "tagNamespace", &ns_id).and_then(|ns| {
                let mut b: Map<String, Value> = input.body.as_object().cloned().unwrap_or_default();
                let name = b
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if self
                    .tag(ctx, &ns_id, &name)
                    .is_ok_and(|t| t["lifecycleState"] != "DELETED")
                {
                    return Err(conflict(format!("A tag named '{name}' already exists.")));
                }
                b.insert("id".into(), json!(self.new_id("tagdefinition")));
                b.insert("tagNamespaceId".into(), json!(ns_id));
                b.insert("tagNamespaceName".into(), ns["name"].clone());
                b.insert("compartmentId".into(), ns["compartmentId"].clone());
                b.insert("isRetired".into(), json!(false));
                b.entry("isCostTracking").or_insert(json!(false));
                b.entry("validator").or_insert(Value::Null);
                b.insert("lifecycleState".into(), json!("ACTIVE"));
                b.insert("timeCreated".into(), json!(self.now()));
                b.entry("freeformTags").or_insert(json!({}));
                b.entry("definedTags").or_insert(json!({}));
                let v = Value::Object(b);
                self.put_tag(ctx, &v).map(|()| Reply::Json(v))
            }),
            "ListTags" => self
                .get(ctx, "tagNamespace", &ns_id)
                .map(|_| Reply::Raw(OpOutput::json(Value::Array(self.tags_in(ctx, &ns_id))))),
            "GetTag" | "UpdateTag" | "DeleteTag" => {
                let name = input.param("tagName").unwrap_or_default();
                self.tag(ctx, &ns_id, name).and_then(|cur| match op {
                    "GetTag" => Ok(Reply::Json(cur)),
                    "UpdateTag" => {
                        let v = self.merge(cur, &input.body);
                        self.put_tag(ctx, &v).map(|()| Reply::Json(v))
                    }
                    _ => {
                        let mut v = cur;
                        v["lifecycleState"] = json!("DELETED");
                        v["isRetired"] = json!(true);
                        self.put_tag(ctx, &v)?;
                        Ok(Reply::Raw(work_request(&self.new_id("taggingworkrequest"))))
                    }
                })
            }
            "GetTaggingWorkRequest" => {
                let id = input.param("workRequestId").unwrap_or_default();
                if !id.starts_with("ocid1.taggingworkrequest.") {
                    return Some(Err(not_found("work request", id)));
                }
                let now = self.now();
                Ok(Reply::Json(json!({
                    "id": id,
                    "compartmentId": tenancy,
                    "status": "SUCCEEDED",
                    "percentComplete": 100.0,
                    "resources": [],
                    "timeAccepted": now,
                    "timeStarted": now,
                    "timeFinished": now,
                })))
            }
            _ => return None,
        })
    }
}

enum Reply {
    Json(Value),
    Raw(OpOutput),
}
