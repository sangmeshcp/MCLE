#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static GROUP: Kind = Kind::new("sm.secret_group", "Secret group");
static SECRET: Kind = Kind::new("sm.secret", "Secret");

/// Secret types MCLE stores, and the field holding each one's secret data.
const TYPES: [(&str, &[&str]); 3] = [
    ("arbitrary", &["payload"]),
    ("username_password", &["password"]),
    ("kv", &["data"]),
];

/// Fields every secret's metadata carries; the rest of a request body is type-specific.
const COMMON: [&str; 6] = [
    "name",
    "description",
    "labels",
    "custom_metadata",
    "secret_group_id",
    "expiration_date",
];

pub struct SecretsManager {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(SecretsManager {
        records: Records::new(host),
    })
}

fn bad(msg: impl Into<String>) -> CloudError {
    records::invalid(msg).with_code("bad_request")
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && s.matches('-').count() == 4
}

fn data_fields(ty: &str) -> &'static [&'static str] {
    TYPES.iter().find(|t| t.0 == ty).map_or(&[], |t| t.1)
}

fn strip(v: &Value, fields: &[&str]) -> Value {
    let mut v = v.clone();
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_') && !fields.contains(&k.as_str()));
    }
    v
}

struct Req<'a> {
    ctx: &'a RequestContext,
    input: &'a OpInput,
    guid: String,
    region: String,
}

impl Req<'_> {
    fn key(&self, id: &str) -> String {
        format!("{}/{id}", self.guid)
    }

    fn crn(&self, ty: &str, id: &str) -> String {
        records::crn(
            self.ctx,
            "secrets-manager",
            &self.region,
            &self.guid,
            ty,
            id,
        )
    }
}

impl SecretsManager {
    fn now(&self) -> String {
        self.records.now()
    }

    fn groups(&self, r: &Req) -> Vec<Value> {
        let mut out = vec![
            json!({"id": "default", "name": "default", "description": "The default secret group.",
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"}),
        ];
        out.extend(self.records.children(r.ctx, &GROUP, "/_instance", &r.guid));
        out
    }

    fn group(&self, r: &Req, id: &str) -> Result<Value, CloudError> {
        self.groups(r)
            .into_iter()
            .find(|g| g["id"] == id)
            .ok_or_else(|| not_found("Secret group", id))
    }

    fn secrets(&self, r: &Req) -> Vec<Value> {
        self.records.children(r.ctx, &SECRET, "/_instance", &r.guid)
    }

    fn secret(&self, r: &Req, id: &str) -> Result<Value, CloudError> {
        self.records
            .find(r.ctx, &SECRET, &r.key(id))
            .ok_or_else(|| not_found("Secret", id))
    }

    fn create_group(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let name = r.input.body["name"]
            .as_str()
            .filter(|n| (2..=64).contains(&n.len()))
            .ok_or_else(|| bad("name must be 2-64 characters"))?;
        if self.groups(r).iter().any(|g| {
            g["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        }) {
            return Err(
                conflict(format!("A secret group named {name} already exists"))
                    .with_code("secret_group_conflict"),
            );
        }
        let id = self.records.uuid();
        let now = self.now();
        let g = json!({"id": id, "name": name, "description": r.input.body["description"].as_str().unwrap_or_default(),
            "created_at": now, "updated_at": now, "_instance": r.guid});
        self.records.create(r.ctx, &GROUP, &r.key(&id), g.clone())?;
        Ok(OpOutput::json_status(201, strip(&g, &[])))
    }

    fn update_group(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        self.group(r, id)?;
        if id == "default" {
            return Err(bad("The default secret group cannot be changed"));
        }
        let mut patch = Map::new();
        for k in ["name", "description"] {
            if let Some(v) = r.input.body.get(k).filter(|v| v.is_string()) {
                patch.insert(k.into(), v.clone());
            }
        }
        let g = self
            .records
            .patch(r.ctx, &GROUP, &r.key(id), &Value::Object(patch))?;
        Ok(OpOutput::json(strip(&g, &[])))
    }

    fn delete_group(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        self.group(r, id)?;
        if id == "default" {
            return Err(bad("The default secret group cannot be deleted"));
        }
        if self.secrets(r).iter().any(|s| s["secret_group_id"] == id) {
            return Err(conflict(format!("Secret group {id} still has secrets"))
                .with_code("secret_group_not_empty"));
        }
        self.records.delete(r.ctx, &GROUP, &r.key(id))?;
        Ok(OpOutput::empty(204))
    }

    /// The secret data of a new version of type `ty` from `body`.
    fn version_data(&self, ty: &str, body: &Value) -> Result<Map<String, Value>, CloudError> {
        let mut data = Map::new();
        match ty {
            "arbitrary" => {
                let p = body["payload"]
                    .as_str()
                    .ok_or_else(|| bad("payload is required"))?;
                data.insert("payload".into(), json!(p));
            }
            "username_password" => {
                let p = match body["password"].as_str() {
                    Some(p) => p.to_string(),
                    None => {
                        let raw = format!("{}{}", self.records.uuid(), self.records.uuid())
                            .replace('-', "");
                        raw.char_indices()
                            .map(|(i, c)| {
                                if i % 5 == 0 {
                                    c.to_ascii_uppercase()
                                } else {
                                    c
                                }
                            })
                            .take(32)
                            .collect()
                    }
                };
                data.insert("password".into(), json!(p));
            }
            "kv" => {
                let d = body
                    .get("data")
                    .filter(|d| d.is_object())
                    .ok_or_else(|| bad("data must be an object"))?;
                data.insert("data".into(), d.clone());
            }
            _ => {}
        }
        Ok(data)
    }

    fn create_secret(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let body = &r.input.body;
        let ty = body["secret_type"]
            .as_str()
            .ok_or_else(|| bad("secret_type is required"))?;
        if !TYPES.iter().any(|t| t.0 == ty) {
            return Err(CloudError::not_implemented(
                "secretsmanager",
                &format!("secret_type {ty}"),
            ));
        }
        let name = body["name"]
            .as_str()
            .filter(|n| (2..=256).contains(&n.len()))
            .ok_or_else(|| bad("name must be 2-256 characters"))?;
        let group = body["secret_group_id"]
            .as_str()
            .unwrap_or("default")
            .to_string();
        self.group(r, &group)?;
        if self.secrets(r).iter().any(|s| {
            s["name"] == name && s["secret_type"] == ty && s["secret_group_id"] == group.as_str()
        }) {
            return Err(conflict(format!(
                "A {ty} secret named {name} already exists in group {group}"
            ))
            .with_code("secret_already_exists"));
        }
        if ty == "username_password" && body["username"].as_str().is_none() {
            return Err(bad("username is required"));
        }
        let data = self.version_data(ty, body)?;
        let id = self.records.uuid();
        let now = self.now();
        let mut s = json!({
            "id": id, "name": name, "secret_type": ty, "secret_group_id": group,
            "description": body["description"].as_str().unwrap_or_default(),
            "labels": body.get("labels").cloned().unwrap_or(json!([])),
            "custom_metadata": body.get("custom_metadata").cloned().unwrap_or(json!({})),
            "crn": r.crn("secret", &id), "created_by": r.ctx.principal.id, "created_at": now, "updated_at": now,
            "downloaded": false, "locks_total": 0, "versions_total": 1, "state": 1, "state_description": "active",
            "_instance": r.guid,
        });
        for k in ["expiration_date", "username"] {
            if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                s[k] = v.clone();
            }
        }
        if ty == "username_password" {
            s["rotation"] = body
                .get("rotation")
                .cloned()
                .unwrap_or(json!({"auto_rotate": false}));
            if s["rotation"]["auto_rotate"] == true {
                s["next_rotation_date"] = json!(now);
            }
            let mut policy = json!({"length": 32, "include_digits": true, "include_symbols": true, "include_uppercase": true});
            records::merge(&mut policy, &body["password_generation_policy"]);
            s["password_generation_policy"] = policy;
        }
        let version = self.version(r, &id, data, body.get("version_custom_metadata"), &now);
        s["_versions"] = json!([version]);
        self.records
            .create(r.ctx, &SECRET, &r.key(&id), s.clone())?;
        Ok(OpOutput::json_status(201, self.render(&s, true)))
    }

    fn version(
        &self,
        r: &Req,
        secret: &str,
        data: Map<String, Value>,
        custom: Option<&Value>,
        now: &str,
    ) -> Value {
        let mut v = json!({"id": self.records.uuid(), "secret_id": secret, "created_at": now, "created_by": r.ctx.principal.id,
            "downloaded": false, "payload_available": true, "auto_rotated": false,
            "version_custom_metadata": custom.cloned().unwrap_or(json!({}))});
        for (k, x) in data {
            v[k] = x;
        }
        v
    }

    /// A secret with the current version's data, or its metadata alone.
    fn render(&self, s: &Value, with_data: bool) -> Value {
        let ty = s["secret_type"].as_str().unwrap_or_default();
        let fields = data_fields(ty);
        let mut out = strip(s, fields);
        if with_data {
            if let Some(cur) = s["_versions"].as_array().and_then(|v| v.last()) {
                for f in fields {
                    out[*f] = cur[*f].clone();
                }
            }
        }
        out
    }

    fn get_secret(&self, r: &Req, id: &str, with_data: bool) -> Result<OpOutput, CloudError> {
        let s = self.secret(r, id)?;
        if with_data {
            self.records.modify(r.ctx, &SECRET, &r.key(id), |x| {
                x["downloaded"] = json!(true);
                Ok(())
            })?;
        }
        Ok(OpOutput::json(self.render(&s, with_data)))
    }

    fn update_metadata(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let s = self.secret(r, id)?;
        let body = &r.input.body;
        let mut patch = Map::new();
        for k in COMMON.iter().filter(|k| **k != "secret_group_id") {
            if let Some(v) = body.get(*k).filter(|v| !v.is_null()) {
                patch.insert((*k).into(), v.clone());
            }
        }
        for k in ["rotation", "password_generation_policy"] {
            if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                if s.get(k).is_none() {
                    return Err(bad(format!(
                        "{k} does not apply to {} secrets",
                        s["secret_type"].as_str().unwrap_or_default()
                    )));
                }
                patch.insert(k.into(), v.clone());
            }
        }
        if let Some(n) = patch.get("name").and_then(Value::as_str) {
            if self.secrets(r).iter().any(|o| {
                o["name"] == n
                    && o["id"] != id
                    && o["secret_type"] == s["secret_type"]
                    && o["secret_group_id"] == s["secret_group_id"]
            }) {
                return Err(conflict(format!("A secret named {n} already exists"))
                    .with_code("secret_already_exists"));
            }
        }
        let now = self.now();
        let (s, ()) = self.records.modify(r.ctx, &SECRET, &r.key(id), |x| {
            for (k, v) in patch {
                x[k.as_str()] = v;
            }
            x["updated_at"] = json!(now);
            Ok(())
        })?;
        Ok(OpOutput::json(self.render(&s, false)))
    }

    fn create_version(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let s = self.secret(r, id)?;
        let ty = s["secret_type"].as_str().unwrap_or_default().to_string();
        let data = self.version_data(&ty, &r.input.body)?;
        let now = self.now();
        let v = self.version(
            r,
            id,
            data,
            r.input.body.get("version_custom_metadata"),
            &now,
        );
        let vv = v.clone();
        self.records.modify(r.ctx, &SECRET, &r.key(id), |x| {
            if let Some(a) = x["_versions"].as_array_mut() {
                a.push(vv);
                if a.len() > 50 {
                    a.remove(0);
                }
            }
            x["versions_total"] = json!(x["versions_total"].as_u64().unwrap_or(1) + 1);
            x["updated_at"] = json!(now);
            Ok(())
        })?;
        Ok(OpOutput::json_status(
            201,
            self.version_view(&s, &v, true, "current"),
        ))
    }

    fn version_view(&self, s: &Value, v: &Value, with_data: bool, alias: &str) -> Value {
        let fields = data_fields(s["secret_type"].as_str().unwrap_or_default());
        let mut out = if with_data {
            v.clone()
        } else {
            strip(v, fields)
        };
        for k in ["secret_type", "secret_group_id", "name", "crn", "username"] {
            if let Some(x) = s.get(k) {
                out[k] = x.clone();
            }
        }
        if !alias.is_empty() {
            out["alias"] = json!(alias);
        }
        out
    }

    /// Version `id` of a secret: an id, `current` or `previous`.
    fn find_version(&self, s: &Value, id: &str) -> Option<(Value, &'static str)> {
        let vs = s["_versions"].as_array()?;
        match id {
            "current" => vs.last().map(|v| (v.clone(), "current")),
            "previous" => vs
                .len()
                .checked_sub(2)
                .and_then(|i| vs.get(i))
                .map(|v| (v.clone(), "previous")),
            _ => {
                let i = vs.iter().position(|v| v["id"] == id)?;
                let alias = if i + 1 == vs.len() {
                    "current"
                } else if i + 2 == vs.len() {
                    "previous"
                } else {
                    ""
                };
                Some((vs[i].clone(), alias))
            }
        }
    }

    fn versions(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let sid = r.input.param("secret_id").unwrap_or_default();
        let s = self.secret(r, sid)?;
        if op == "list_secret_versions" {
            let vs = s["_versions"].as_array().cloned().unwrap_or_default();
            let n = vs.len();
            let items: Vec<Value> = vs
                .iter()
                .enumerate()
                .rev()
                .map(|(i, v)| {
                    self.version_view(
                        &s,
                        v,
                        false,
                        if i + 1 == n {
                            "current"
                        } else if i + 2 == n {
                            "previous"
                        } else {
                            ""
                        },
                    )
                })
                .collect();
            return Ok(OpOutput::json(json!({"versions": items, "total_count": n})));
        }
        let id = r.input.param("id").unwrap_or_default();
        let (v, alias) = self
            .find_version(&s, id)
            .ok_or_else(|| not_found("Secret version", id))?;
        let vid = v["id"].clone();
        match op {
            "get_secret_version" => Ok(OpOutput::json(self.version_view(&s, &v, true, alias))),
            "get_secret_version_metadata" => {
                Ok(OpOutput::json(self.version_view(&s, &v, false, alias)))
            }
            _ => {
                let custom = r
                    .input
                    .body
                    .get("version_custom_metadata")
                    .cloned()
                    .unwrap_or(json!({}));
                let (s, ()) = self.records.modify(r.ctx, &SECRET, &r.key(sid), |x| {
                    for ver in x["_versions"].as_array_mut().into_iter().flatten() {
                        if ver["id"] == vid {
                            ver["version_custom_metadata"] = custom.clone();
                        }
                    }
                    Ok(())
                })?;
                let (v, alias) = self
                    .find_version(&s, id)
                    .ok_or_else(|| not_found("Secret version", id))?;
                Ok(OpOutput::json(self.version_view(&s, &v, false, alias)))
            }
        }
    }

    fn handle(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let id = r.input.param("id").unwrap_or_default().to_string();
        match op {
            "create_secret_group" => self.create_group(r),
            "list_secret_groups" => {
                let gs: Vec<Value> = self.groups(r).iter().map(|g| strip(g, &[])).collect();
                Ok(OpOutput::json(
                    json!({"total_count": gs.len(), "secret_groups": gs}),
                ))
            }
            "get_secret_group" => Ok(OpOutput::json(strip(&self.group(r, &id)?, &[]))),
            "update_secret_group" => self.update_group(r, &id),
            "delete_secret_group" => self.delete_group(r, &id),
            "create_secret" => self.create_secret(r),
            "list_secrets" => {
                let q = |k: &str| r.input.query(k);
                let groups: Option<Vec<&str>> = q("groups").map(|g| g.split(',').collect());
                let types: Option<Vec<&str>> = q("secret_types").map(|g| g.split(',').collect());
                let items: Vec<Value> = self
                    .secrets(r)
                    .iter()
                    .filter(|s| {
                        groups
                            .as_ref()
                            .is_none_or(|g| g.iter().any(|x| s["secret_group_id"] == *x))
                    })
                    .filter(|s| {
                        types
                            .as_ref()
                            .is_none_or(|t| t.iter().any(|x| s["secret_type"] == *x))
                    })
                    .filter(|s| {
                        q("search")
                            .is_none_or(|t| s["name"].as_str().is_some_and(|n| n.contains(t)))
                    })
                    .map(|s| self.render(s, false))
                    .collect();
                Ok(OpOutput::json(
                    json!({"total_count": items.len(), "limit": 200, "offset": 0, "secrets": items}),
                ))
            }
            "get_secret" => self.get_secret(r, &id, true),
            "get_secret_metadata" => self.get_secret(r, &id, false),
            "update_secret_metadata" => self.update_metadata(r, &id),
            "delete_secret" => {
                self.secret(r, &id)?;
                self.records.delete(r.ctx, &SECRET, &r.key(&id))?;
                Ok(OpOutput::empty(204))
            }
            "get_secret_by_name_type" => {
                let p = |k: &str| r.input.param(k).unwrap_or_default();
                let group = self
                    .groups(r)
                    .into_iter()
                    .find(|g| g["name"] == p("secret_group_name"))
                    .ok_or_else(|| not_found("Secret group", p("secret_group_name")))?;
                let s = self
                    .secrets(r)
                    .into_iter()
                    .find(|s| {
                        s["name"] == p("name")
                            && s["secret_type"] == p("secret_type")
                            && s["secret_group_id"] == group["id"]
                    })
                    .ok_or_else(|| not_found("Secret", p("name")))?;
                Ok(OpOutput::json(self.render(&s, true)))
            }
            "create_secret_version" => {
                self.create_version(r, r.input.param("secret_id").unwrap_or_default())
            }
            "list_secret_versions"
            | "get_secret_version"
            | "get_secret_version_metadata"
            | "update_secret_version_metadata" => self.versions(r, op),
            _ => Err(CloudError::not_implemented("secretsmanager", op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for SecretsManager {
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
        let host = input
            .headers
            .iter()
            .find(|(k, _)| k == "host")
            .map(|(_, v)| v.as_str())
            .unwrap_or_default();
        let guid = host
            .split('.')
            .find(|l| is_uuid(l))
            .unwrap_or_default()
            .to_string();
        let instance = self
            .records
            .instance(ctx, "secrets-manager", &guid)
            .ok_or_else(|| not_found("Secrets Manager instance", &guid))?;
        let r = Req {
            ctx,
            input: &input,
            region: instance["region_id"]
                .as_str()
                .map_or_else(|| records::region(ctx, &input), str::to_string),
            guid,
        };
        self.handle(&r, meta.name)
    }
}
