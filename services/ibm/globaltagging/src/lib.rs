#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::records::{Kind, Records};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static TAGS: Kind = Kind::new("tags", "Tags");
/// Tags made with `create_tag`, which exist before they are attached to anything.
static CREATED: Kind = Kind::new("tags.created", "Tag");

/// Tags attached to resources by CRN, by type (`user`, `access`, `service`), and the
/// search API that reads them back.
pub struct GlobalTagging {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(GlobalTagging {
        records: Records::new(host),
    })
}

fn field(tag_type: &str) -> &'static str {
    match tag_type {
        "access" => "access_tags",
        "service" => "service_tags",
        _ => "tags",
    }
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

impl GlobalTagging {
    fn entry(&self, ctx: &RequestContext, crn: &str) -> Value {
        self.records.find(ctx, &TAGS, crn).unwrap_or_else(
            || json!({"crn": crn, "tags": [], "access_tags": [], "service_tags": []}),
        )
    }

    fn change(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        attach: bool,
    ) -> Result<Value, CloudError> {
        let ty = field(input.query("tag_type").unwrap_or("user"));
        let mut names = strs(&input.body["tag_names"]);
        names.extend(input.body["tag_name"].as_str().map(str::to_string));
        let mut results = Vec::new();
        for r in input.body["resources"].as_array().into_iter().flatten() {
            let crn = r["resource_id"].as_str().unwrap_or_default();
            let mut e = self.entry(ctx, crn);
            let mut tags = strs(&e[ty]);
            for n in &names {
                let n = n.trim().to_lowercase();
                if attach && !tags.contains(&n) {
                    tags.push(n);
                } else if !attach {
                    tags.retain(|t| *t != n);
                }
            }
            e[ty] = json!(tags);
            self.records.put(ctx, &TAGS, crn, &e)?;
            results.push(json!({"resource_id": crn, "is_error": false}));
        }
        Ok(json!({ "results": results }))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        Ok(match op {
            "attach_tag" => OpOutput::json(self.change(ctx, input, true)?),
            "detach_tag" => OpOutput::json(self.change(ctx, input, false)?),
            "create_tag" => {
                let tag_type = input.query("tag_type").unwrap_or("user");
                let names = strs(&input.body["tag_names"]);
                if names.is_empty() || !matches!(tag_type, "user" | "access") {
                    return Err(CloudError::invalid(
                        "tag_names is required and tag_type must be user or access.",
                    ));
                }
                let mut results = Vec::new();
                for n in names {
                    let n = n.trim().to_lowercase();
                    let v = json!({"name": n, "type": tag_type});
                    self.records
                        .put(ctx, &CREATED, &format!("{tag_type}/{n}"), &v)?;
                    results.push(json!({"tag_name": n, "is_error": false}));
                }
                OpOutput::json(json!({ "results": results }))
            }
            "list_tags" => {
                let ty = field(input.query("tag_type").unwrap_or("user"));
                let mut names: Vec<String> = match input.query("attached_to") {
                    Some(crn) => strs(&self.entry(ctx, crn)[ty]),
                    None => self
                        .records
                        .all(ctx, &TAGS)
                        .iter()
                        .flat_map(|e| strs(&e[ty]))
                        .collect(),
                };
                if input.query("attached_to").is_none()
                    && input.query("attached_only") != Some("true")
                {
                    let tag_type = input.query("tag_type").unwrap_or("user");
                    names.extend(
                        self.records
                            .all(ctx, &CREATED)
                            .iter()
                            .filter(|t| t["type"] == tag_type)
                            .filter_map(|t| t["name"].as_str().map(str::to_string)),
                    );
                }
                names.sort();
                names.dedup();
                let items: Vec<Value> = names.into_iter().map(|n| json!({ "name": n })).collect();
                OpOutput::json(
                    json!({"total_count": items.len(), "offset": 0, "limit": 1000, "items": items}),
                )
            }
            "delete_tag" => {
                let name = input.param("tag_name").unwrap_or_default();
                let ty = field(input.query("tag_type").unwrap_or("user"));
                let used = self
                    .records
                    .all(ctx, &TAGS)
                    .iter()
                    .any(|e| strs(&e[ty]).iter().any(|t| t == name));
                let key = format!("{}/{name}", input.query("tag_type").unwrap_or("user"));
                if !used && self.records.find(ctx, &CREATED, &key).is_some() {
                    self.records.delete(ctx, &CREATED, &key)?;
                }
                OpOutput::json(json!({"results": [{"tag_name": name, "is_error": used}]}))
            }
            "delete_tag_all" => {
                OpOutput::json(json!({"total_count": 0, "errors": false, "items": []}))
            }
            _ => {
                let q = input.body["query"].as_str().unwrap_or_default();
                let crn = q
                    .strip_prefix("crn:\"")
                    .and_then(|r| r.strip_suffix('"'))
                    .unwrap_or_default();
                let items: Vec<Value> = self.records.find(ctx, &TAGS, crn).into_iter().collect();
                OpOutput::json(json!({"items": items, "limit": 10, "search_cursor": null}))
            }
        })
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for GlobalTagging {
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
        self.handle(ctx, meta.name, &input)
    }
}
