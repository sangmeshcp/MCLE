#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::{self, not_found};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct AccessGroups {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(AccessGroups { host: host.clone() })
}

fn member_key(group: &str, iam_id: &str) -> String {
    format!("{group}/{iam_id}")
}

fn check_rule(body: &Value) -> Result<(), CloudError> {
    let conditions = body["conditions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let complete = |c: &Value| {
        ["claim", "operator", "value"]
            .iter()
            .all(|k| c[*k].as_str().is_some_and(|v| !v.is_empty()))
    };
    let ok = body["expiration"]
        .as_u64()
        .is_some_and(|e| (1..=24).contains(&e))
        && body["realm_name"].as_str().is_some_and(|r| !r.is_empty())
        && !conditions.is_empty()
        && conditions.iter().all(complete);
    ok.then_some(()).ok_or_else(|| {
        CloudError::invalid(
            "A rule needs a realm_name, an expiration of 1 to 24 hours and complete conditions.",
        )
        .with_code("invalid_body")
    })
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for AccessGroups {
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
        let (h, sb) = (&self.host, &ctx.sandbox);
        let gid = input
            .param("access_group_id")
            .unwrap_or_default()
            .to_string();
        let group =
            || access::get(h, sb, "group", &gid).ok_or_else(|| not_found("Access group", &gid));
        let href = |id: &str| format!("{}/v2/groups/{id}", ctx.public_base_url);
        Ok(match meta.name {
            "create_access_group" => {
                let account = input.query("account_id").unwrap_or_default();
                let name = input.body_str("name").unwrap_or_default();
                if access::all(h, sb, "group")
                    .iter()
                    .any(|g| g["account_id"] == account && g["name"] == name)
                {
                    return Err(CloudError::new(
                        mcle_sdk::error::ErrorKind::Conflict,
                        format!("Access group {name} already exists."),
                    )
                    .with_code("conflict"));
                }
                let id = format!("AccessGroupId-{}", h.ids.uuid());
                let now = access::now(h);
                let g = json!({
                    "id": id, "name": name, "description": input.body.get("description").cloned().unwrap_or(json!("")),
                    "account_id": account, "created_at": now, "created_by_id": ctx.principal.id,
                    "last_modified_at": now, "last_modified_by_id": ctx.principal.id, "href": href(&id), "is_federated": false,
                });
                access::put(h, sb, "group", &id, &g)?;
                OpOutput::json_status(201, g)
            }
            "list_access_groups" => {
                let account = input.query("account_id").unwrap_or_default();
                let groups: Vec<Value> = access::all(h, sb, "group")
                    .into_iter()
                    .filter(|g| g["account_id"] == account)
                    .collect();
                OpOutput::json(
                    json!({"limit": 100, "offset": 0, "total_count": groups.len(), "groups": groups}),
                )
            }
            "get_access_group" => OpOutput::json(group()?).with_header("etag", "1"),
            "update_access_group" => {
                let mut g = group()?;
                for k in ["name", "description"] {
                    if let Some(v) = input.body.get(k) {
                        g[k] = v.clone();
                    }
                }
                g["last_modified_at"] = json!(access::now(h));
                access::put(h, sb, "group", &gid, &g)?;
                OpOutput::json(g)
            }
            "delete_access_group" => {
                group()?;
                let members = access::all(h, sb, "member")
                    .into_iter()
                    .filter(|m| m["group_id"] == gid.as_str())
                    .collect::<Vec<_>>();
                if !members.is_empty() && input.query("force") != Some("true") {
                    return Err(CloudError::new(
                        mcle_sdk::error::ErrorKind::Conflict,
                        "Access group has members; use force=true.",
                    )
                    .with_code("conflict"));
                }
                for m in members {
                    access::delete(
                        h,
                        sb,
                        "member",
                        &member_key(&gid, m["iam_id"].as_str().unwrap_or_default()),
                    );
                }
                for r in access::all(h, sb, "group-rule")
                    .into_iter()
                    .filter(|r| r["access_group_id"] == gid.as_str())
                {
                    let id = r["id"].as_str().unwrap_or_default();
                    access::delete(h, sb, "group-rule", id);
                }
                access::delete(h, sb, "group", &gid);
                OpOutput::empty(204)
            }
            "add_members_to_access_group" => {
                group()?;
                let now = access::now(h);
                let mut out = Vec::new();
                for m in input
                    .body
                    .get("members")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let iam_id = m["iam_id"].as_str().unwrap_or_default();
                    let rec = json!({"group_id": gid, "iam_id": iam_id, "type": m["type"], "created_at": now, "created_by_id": ctx.principal.id});
                    access::put(h, sb, "member", &member_key(&gid, iam_id), &rec)?;
                    out.push(json!({"iam_id": iam_id, "type": m["type"], "created_at": now, "created_by_id": ctx.principal.id, "status_code": 200}));
                }
                OpOutput::json_status(207, json!({ "members": out }))
            }
            "list_access_group_members" => {
                group()?;
                let members: Vec<Value> = access::all(h, sb, "member")
                    .into_iter()
                    .filter(|m| m["group_id"] == gid.as_str())
                    .map(|m| json!({"iam_id": m["iam_id"], "type": m["type"], "created_at": m["created_at"], "created_by_id": m["created_by_id"]}))
                    .collect();
                OpOutput::json(
                    json!({"limit": 100, "offset": 0, "total_count": members.len(), "members": members}),
                )
            }
            "is_member_of_access_group" | "remove_member_from_access_group" => {
                group()?;
                let iam_id = input.param("iam_id").unwrap_or_default();
                let key = member_key(&gid, iam_id);
                let found = if meta.name.starts_with("is_") {
                    access::get(h, sb, "member", &key)
                } else {
                    access::delete(h, sb, "member", &key)
                };
                found.ok_or_else(|| not_found("Member", iam_id))?;
                OpOutput::empty(204)
            }
            "list_access_group_rules" => {
                group()?;
                let rules: Vec<Value> = access::all(h, sb, "group-rule")
                    .into_iter()
                    .filter(|r| r["access_group_id"] == gid.as_str())
                    .collect();
                OpOutput::json(json!({ "rules": rules }))
            }
            "add_access_group_rule"
            | "get_access_group_rule"
            | "replace_access_group_rule"
            | "remove_access_group_rule" => {
                group()?;
                let rule_id = input.param("rule_id").unwrap_or_default();
                let found = || {
                    access::get(h, sb, "group-rule", rule_id)
                        .filter(|r| r["access_group_id"] == gid.as_str())
                        .ok_or_else(|| not_found("Rule", rule_id))
                };
                match meta.name {
                    "get_access_group_rule" => OpOutput::json(found()?).with_header("etag", "1"),
                    "remove_access_group_rule" => {
                        found()?;
                        access::delete(h, sb, "group-rule", rule_id);
                        OpOutput::empty(204)
                    }
                    verb => {
                        check_rule(&input.body)?;
                        let now = access::now(h);
                        let adding = verb == "add_access_group_rule";
                        let mut rule = if adding {
                            json!({
                                "id": format!("ClaimRule-{}", h.ids.uuid()),
                                "access_group_id": gid,
                                "account_id": group()?["account_id"],
                                "created_at": now,
                                "created_by_id": ctx.principal.id,
                            })
                        } else {
                            found()?
                        };
                        for k in ["name", "expiration", "realm_name", "conditions"] {
                            rule[k] = input.body[k].clone();
                        }
                        rule["last_modified_at"] = json!(now);
                        rule["last_modified_by_id"] = json!(ctx.principal.id);
                        let id = rule["id"].as_str().unwrap_or_default().to_string();
                        access::put(h, sb, "group-rule", &id, &rule)?;
                        let status = if adding { 201 } else { 200 };
                        OpOutput::json_status(status, rule).with_header("etag", "1")
                    }
                }
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}
