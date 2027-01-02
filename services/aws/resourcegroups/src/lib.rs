#![forbid(unsafe_code)]

//! Resource groups defined by tag queries, answered through the Tagging API.

#[path = "../gen/mod.rs"]
pub mod gen;

mod query;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

type Tags = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
struct Group {
    /// As GetGroup reports it.
    view: Value,
    #[serde(default)]
    query: Value,
    #[serde(default)]
    configuration: Value,
    #[serde(default)]
    tags: Tags,
}

pub struct ResourceGroups {
    host: Host,
    store: Store<Group>,
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ResourceGroups {
        host: host.clone(),
        store: Store::new(host.state.clone(), "resourcegroups"),
        lock: tokio::sync::Mutex::new(()),
    })
}

fn bad(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequestException")
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn key(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = location(ctx);
    format!("{account}/{region}/group/{name}")
}

fn arn(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = location(ctx);
    format!("arn:aws:resource-groups:{region}:{account}:group/{name}")
}

fn add_tags(tags: &mut Tags, given: &Value) -> Result<(), CloudError> {
    for (k, v) in given.as_object().into_iter().flatten() {
        let v = v.as_str().unwrap_or_default();
        if k.is_empty() || k.len() > 128 || k.starts_with("aws:") || v.len() > 256 {
            return Err(bad(
                "a tag key is 1 to 128 characters not starting with aws:, its value at most 256",
            ));
        }
        tags.insert(k.clone(), v.into());
    }
    match tags.len() {
        0..=50 => Ok(()),
        _ => Err(bad("at most 50 tags")),
    }
}

const DETAILS: [&str; 4] = ["Description", "Criticality", "Owner", "DisplayName"];

fn check_details(b: &Value) -> Result<(), CloudError> {
    if b["Description"].as_str().is_some_and(|d| d.len() > 1024) {
        return Err(bad("Description is at most 1024 characters"));
    }
    if !b["Criticality"].is_null()
        && !b["Criticality"]
            .as_u64()
            .is_some_and(|c| (1..=10).contains(&c))
    {
        return Err(bad("Criticality is from 1 to 10"));
    }
    Ok(())
}

fn configurations(v: &Value) -> Result<Value, CloudError> {
    let items = v.as_array().filter(|a| a.len() <= 2);
    let ok = items.is_some_and(|a| {
        a.iter().all(|c| {
            c["Type"]
                .as_str()
                .is_some_and(|t| t.starts_with("AWS::") && t.split("::").count() == 3)
        })
    });
    match ok {
        true => Ok(v.clone()),
        false => Err(bad(
            "Configuration is at most two items with an AWS::Service::Type",
        )),
    }
}

impl ResourceGroups {
    /// The group a request names by `GroupName`, `Group` (name or ARN) or `Arn`.
    fn group(&self, ctx: &RequestContext, named: Option<&str>) -> Result<Group, CloudError> {
        let named = named
            .filter(|n| !n.is_empty())
            .ok_or_else(|| bad("GroupName or Group is required"))?;
        let name = match named.strip_prefix(&arn(ctx, "")) {
            Some(name) => name,
            None => named,
        };
        self.store
            .get(&ctx.sandbox, &key(ctx, name))
            .ok_or_else(|| {
                CloudError::not_found(format!("Group not found: {named}"))
                    .with_code("NotFoundException")
            })
    }

    fn named(b: &Value) -> Option<&str> {
        b["Group"].as_str().or_else(|| b["GroupName"].as_str())
    }

    fn save(&self, ctx: &RequestContext, g: &Group) -> Result<(), CloudError> {
        let name = g.view["Name"].as_str().unwrap_or_default();
        self.store.put(&ctx.sandbox, &key(ctx, name), g)
    }

    fn groups(&self, ctx: &RequestContext) -> Vec<Group> {
        self.store
            .list(&ctx.sandbox, &key(ctx, ""))
            .into_iter()
            .map(|(_, g)| g)
            .collect()
    }

    fn create(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = b["Name"].as_str().unwrap_or_default();
        let valid = !name.is_empty()
            && name.len() <= 300
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
        if !valid || name.to_ascii_lowercase().starts_with("aws") {
            return Err(bad(format!("{name:?} is not a group name")));
        }
        if b["ResourceQuery"].is_null() == b["Configuration"].is_null() {
            return Err(bad("a group takes either ResourceQuery or Configuration"));
        }
        check_details(b)?;
        let mut view = json!({ "GroupArn": arn(ctx, name), "Name": name });
        for member in DETAILS {
            if !b[member].is_null() {
                view[member] = b[member].clone();
            }
        }
        let mut g = Group {
            view,
            query: match &b["ResourceQuery"] {
                Value::Null => Value::Null,
                q => {
                    query::Query::parse(q)?;
                    q.clone()
                }
            },
            configuration: match &b["Configuration"] {
                Value::Null => Value::Null,
                c => configurations(c)?,
            },
            tags: Tags::new(),
        };
        add_tags(&mut g.tags, &b["Tags"])?;
        if self.store.get(&ctx.sandbox, &key(ctx, name)).is_some() {
            return Err(bad(format!("a group named {name} already exists")));
        }
        self.save(ctx, &g)?;
        let mut out = json!({ "Group": g.view, "Tags": g.tags });
        if !g.query.is_null() {
            out["ResourceQuery"] = g.query;
        }
        if !g.configuration.is_null() {
            out["GroupConfiguration"] =
                json!({ "Configuration": g.configuration, "Status": "UPDATE_COMPLETE" });
        }
        Ok(out)
    }

    fn list(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        let filters = b["Filters"].as_array().cloned().unwrap_or_default();
        let mut groups = self.groups(ctx);
        for f in &filters {
            let member = match f["Name"].as_str().unwrap_or_default() {
                "owner" => "Owner",
                "display-name" => "DisplayName",
                "criticality" => "Criticality",
                "configuration-type" => "",
                other => return Err(bad(format!("MCLE does not filter groups by {other}"))),
            };
            let values: Vec<&str> = f["Values"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            groups.retain(|g| match member {
                "" => g
                    .configuration
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|c| c["Type"].as_str().is_some_and(|t| values.contains(&t))),
                "Criticality" => values.contains(&g.view[member].to_string().as_str()),
                _ => g.view[member].as_str().is_some_and(|v| values.contains(&v)),
            });
        }
        let items = groups
            .into_iter()
            .map(|g| {
                let name = g.view["Name"].as_str().unwrap_or_default().to_string();
                (name, g.view)
            })
            .collect();
        // The SDKs send these two as query parameters.
        let size = match input.query("maxResults") {
            Some(s) => s.parse().ok(),
            None => b["MaxResults"].as_u64().or(Some(50)),
        };
        let after = input.query("nextToken").or_else(|| b["NextToken"].as_str());
        let (groups, next) = query::page(items, size, after)?;
        let identifiers: Vec<Value> = groups
            .iter()
            .map(|g| {
                let mut i = g.clone();
                if let Some(o) = i.as_object_mut() {
                    if let Some(name) = o.remove("Name") {
                        o.insert("GroupName".into(), name);
                    }
                }
                i
            })
            .collect();
        let mut out = json!({ "GroupIdentifiers": identifiers, "Groups": groups });
        if let Some(next) = next {
            out["NextToken"] = json!(next);
        }
        Ok(out)
    }

    fn tagging_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let resource = input.param("Arn").unwrap_or_default();
        if !resource.starts_with(&arn(ctx, "")) {
            return Err(bad(format!(
                "{resource} is not a group ARN of this account and region"
            )));
        }
        let mut g = self.group(ctx, Some(resource))?;
        match op {
            "GetTags" => Ok(json!({ "Arn": resource, "Tags": g.tags })),
            "Tag" => {
                add_tags(&mut g.tags, &input.body["Tags"])?;
                self.save(ctx, &g)?;
                Ok(json!({ "Arn": resource, "Tags": input.body["Tags"] }))
            }
            _ => {
                let keys = input.body["Keys"].as_array().cloned().unwrap_or_default();
                for k in keys.iter().filter_map(Value::as_str) {
                    g.tags.remove(k);
                }
                self.save(ctx, &g)?;
                Ok(json!({ "Arn": resource, "Keys": keys }))
            }
        }
    }

    fn change(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let mut g = self.group(ctx, Self::named(b))?;
        let name = g.view["Name"].clone();
        match op {
            "GetGroup" => Ok(json!({ "Group": g.view })),
            "UpdateGroup" => {
                check_details(b)?;
                for member in DETAILS {
                    if !b[member].is_null() {
                        g.view[member] = b[member].clone();
                    }
                }
                self.save(ctx, &g)?;
                Ok(json!({ "Group": g.view }))
            }
            "DeleteGroup" => {
                self.store
                    .delete(&ctx.sandbox, &key(ctx, name.as_str().unwrap_or_default()));
                Ok(json!({ "Group": g.view }))
            }
            "GetGroupQuery" | "UpdateGroupQuery" => {
                if g.query.is_null() {
                    return Err(bad("the group has a service configuration, not a query"));
                }
                if op == "UpdateGroupQuery" {
                    query::Query::parse(&b["ResourceQuery"])?;
                    g.query = b["ResourceQuery"].clone();
                    self.save(ctx, &g)?;
                }
                Ok(json!({ "GroupQuery": { "GroupName": name, "ResourceQuery": g.query } }))
            }
            "GetGroupConfiguration" => match g.configuration.is_null() {
                true => Err(bad("the group has no service configuration")),
                false => Ok(json!({ "GroupConfiguration": {
                    "Configuration": g.configuration, "Status": "UPDATE_COMPLETE",
                } })),
            },
            _ => {
                if !g.query.is_null() {
                    return Err(bad("a group with a resource query takes no configuration"));
                }
                g.configuration = configurations(&b["Configuration"])?;
                self.save(ctx, &g)?;
                Ok(json!({}))
            }
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ResourceGroups {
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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let b = &input.body;
        let out = match meta.name {
            "SearchResources" => self.search(ctx, &b["ResourceQuery"], b).await?,
            "ListGroupResources" => self.members(ctx, b).await?,
            name => {
                let _guard = self.lock.lock().await;
                match name {
                    "CreateGroup" => self.create(ctx, b)?,
                    "ListGroups" => self.list(ctx, &input)?,
                    "GetTags" | "Tag" | "Untag" => self.tagging_op(ctx, name, &input)?,
                    "GetGroup"
                    | "UpdateGroup"
                    | "DeleteGroup"
                    | "GetGroupQuery"
                    | "UpdateGroupQuery"
                    | "GetGroupConfiguration"
                    | "PutGroupConfiguration" => self.change(ctx, name, b)?,
                    n => return Err(CloudError::not_implemented("resourcegroups", n)),
                }
            }
        };
        Ok(OpOutput::json(out))
    }
}
