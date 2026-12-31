#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod locks;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_engine_secrets::{
    NewVersion, Rotation, Secret, SecretsEngine, SecretsError, Selector, Version, VersionState,
};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

static GROUP: Kind = Kind::new("sm.secret_group", "Secret group");
static SECRET: Kind = Kind::new("sm.secret", "Secret");
static CONFIG: Kind = Kind::new("sm.configuration", "Configuration");
static REGISTRATION: Kind = Kind::new("sm.registration", "Notifications registration");

const CURRENT: &str = "current";
const PREVIOUS: &str = "previous";
const ROTATION: Rotation<'static> = Rotation {
    current: CURRENT,
    previous: PREVIOUS,
};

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

/// Secret metadata is a record; versions are on the secrets engine, keyed `{instance}/{secret}`,
/// with `current` and `previous` as rotating labels.
pub struct SecretsManager {
    records: Records,
    versions: SecretsEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(SecretsManager {
        records: Records::new(host),
        versions: SecretsEngine::new(host),
        host: host.clone(),
    })
}

fn engine_error(e: SecretsError) -> CloudError {
    match e {
        SecretsError::NoSuchVersion => not_found("Secret version", ""),
        e => CloudError::internal(format!("{e:?}")),
    }
}

fn alias(v: &Version) -> &'static str {
    if v.has(CURRENT) {
        CURRENT
    } else if v.has(PREVIOUS) {
        PREVIOUS
    } else {
        ""
    }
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
        let s = self
            .records
            .find(r.ctx, &SECRET, &r.key(id))
            .ok_or_else(|| not_found("Secret", id))?;
        let s = self.migrate(r, id, s)?;
        self.rotate_if_due(r, id, s)
    }

    /// Moves versions that records from before the secrets engine kept inline.
    fn migrate(&self, r: &Req, id: &str, s: Value) -> Result<Value, CloudError> {
        let Some(old) = s["_versions"].as_array().filter(|_| s.is_object()) else {
            return Ok(s);
        };
        let fields = data_fields(s["secret_type"].as_str().unwrap_or_default());
        let n = old.len();
        let versions = old
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let payload: Map<String, Value> = fields
                    .iter()
                    .filter_map(|f| Some(((*f).to_string(), v.get(*f)?.clone())))
                    .collect();
                let labels = match n - i {
                    1 => vec![CURRENT.to_string()],
                    2 => vec![PREVIOUS.to_string()],
                    _ => Vec::new(),
                };
                let mut meta = strip(v, fields);
                if let Some(m) = meta.as_object_mut() {
                    m.remove("id");
                }
                Version {
                    id: v["id"].as_str().unwrap_or_default().to_string(),
                    seq: i as u64 + 1,
                    labels,
                    state: VersionState::Enabled,
                    payload: Some(Value::Object(payload)),
                    created: v["created_at"]
                        .as_str()
                        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
                        .unwrap_or_else(|| self.host.clock.now()),
                    destroy_at: None,
                    destroyed: None,
                    meta,
                }
            })
            .collect();
        let adopted = self.versions.adopt(
            &r.ctx.sandbox,
            &r.key(id),
            Secret {
                versions,
                next_seq: n as u64,
                deleted: None,
            },
        );
        if adopted.is_err() {
            return Ok(s);
        }
        let (s, ()) = self.records.modify(r.ctx, &SECRET, &r.key(id), |x| {
            if let Some(m) = x.as_object_mut() {
                m.remove("_versions");
            }
            Ok(())
        })?;
        Ok(s)
    }

    fn stored(&self, r: &Req, id: &str) -> Secret {
        self.versions.get(&r.ctx.sandbox, &r.key(id))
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
            if let Some(next) = Self::next_rotation(&s["rotation"], self.host.clock.now())? {
                s["next_rotation_date"] = json!(next);
            }
            let mut policy = json!({"length": 32, "include_digits": true, "include_symbols": true, "include_uppercase": true});
            records::merge(&mut policy, &body["password_generation_policy"]);
            s["password_generation_policy"] = policy;
        }
        self.records
            .create(r.ctx, &SECRET, &r.key(&id), s.clone())?;
        if let Err(e) = self.add_version(r, &id, data, body.get("version_custom_metadata"), &now) {
            let _ = self.records.delete(r.ctx, &SECRET, &r.key(&id));
            return Err(e);
        }
        Ok(OpOutput::json_status(201, self.render(r, &s, true)))
    }

    fn add_version(
        &self,
        r: &Req,
        secret: &str,
        data: Map<String, Value>,
        custom: Option<&Value>,
        now: &str,
    ) -> Result<Version, CloudError> {
        let new = NewVersion {
            id: Some(self.records.uuid()),
            payload: Value::Object(data),
            labels: vec![CURRENT.into()],
            meta: json!({"secret_id": secret, "created_at": now, "created_by": r.ctx.principal.id,
                "downloaded": false, "payload_available": true, "auto_rotated": false,
                "version_custom_metadata": custom.cloned().unwrap_or(json!({}))}),
        };
        self.versions
            .add_version(&r.ctx.sandbox, &r.key(secret), new, Some(ROTATION))
            .map(|(v, _)| v)
            .map_err(engine_error)
    }

    /// A secret with the current version's data, or its metadata alone.
    fn render(&self, r: &Req, s: &Value, with_data: bool) -> Value {
        let ty = s["secret_type"].as_str().unwrap_or_default();
        let fields = data_fields(ty);
        let mut out = strip(s, fields);
        if with_data {
            let id = s["id"].as_str().unwrap_or_default();
            let stored = self.stored(r, id);
            if let Some(Value::Object(p)) = stored
                .find(Selector::Label(CURRENT))
                .and_then(|v| v.payload.as_ref())
            {
                for f in fields {
                    out[*f] = p.get(*f).cloned().unwrap_or(Value::Null);
                }
            }
        }
        out
    }

    fn mark_downloaded(&self, r: &Req, secret: &str, version: &str) -> Result<(), CloudError> {
        self.versions
            .set_meta(
                &r.ctx.sandbox,
                &r.key(secret),
                version,
                json!({"downloaded": true}),
            )
            .map(|_| ())
            .map_err(engine_error)
    }

    fn get_secret(&self, r: &Req, id: &str, with_data: bool) -> Result<OpOutput, CloudError> {
        let s = self.secret(r, id)?;
        if with_data {
            self.records.modify(r.ctx, &SECRET, &r.key(id), |x| {
                x["downloaded"] = json!(true);
                Ok(())
            })?;
            if let Some(v) = self.stored(r, id).find(Selector::Label(CURRENT)) {
                self.mark_downloaded(r, id, &v.id)?;
            }
        }
        Ok(OpOutput::json(self.render(r, &s, with_data)))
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
        let next = match patch.get("rotation") {
            Some(p) => Some(Self::next_rotation(p, self.host.clock.now())?),
            None => None,
        };
        let (s, ()) = self.records.modify(r.ctx, &SECRET, &r.key(id), |x| {
            for (k, v) in patch {
                x[k.as_str()] = v;
            }
            if let Some(next) = next {
                x["next_rotation_date"] = json!(next);
            }
            x["updated_at"] = json!(now);
            Ok(())
        })?;
        Ok(OpOutput::json(self.render(r, &s, false)))
    }

    fn create_version(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let s = self.secret(r, id)?;
        let ty = s["secret_type"].as_str().unwrap_or_default().to_string();
        self.check_rotation_locks(r, &s)?;
        let data = self.version_data(&ty, &r.input.body)?;
        let now = self.now();
        let v = self.add_version(
            r,
            id,
            data,
            r.input.body.get("version_custom_metadata"),
            &now,
        )?;
        let total = self.stored(r, id).versions.len();
        self.records.modify(r.ctx, &SECRET, &r.key(id), |x| {
            x["versions_total"] = json!(total);
            x["updated_at"] = json!(now);
            Ok(())
        })?;
        Ok(OpOutput::json_status(201, self.version_view(&s, &v, true)))
    }

    fn version_view(&self, s: &Value, v: &Version, with_data: bool) -> Value {
        let mut out = v.meta.clone();
        out["id"] = json!(v.id);
        if v.payload.is_none() {
            out["payload_available"] = json!(false);
        }
        if with_data {
            if let Some(Value::Object(p)) = &v.payload {
                for (k, x) in p {
                    out[k.as_str()] = x.clone();
                }
            }
        }
        for k in ["secret_type", "secret_group_id", "name", "crn", "username"] {
            if let Some(x) = s.get(k) {
                out[k] = x.clone();
            }
        }
        let a = alias(v);
        if !a.is_empty() {
            out["alias"] = json!(a);
        }
        out
    }

    fn versions(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let sid = r.input.param("secret_id").unwrap_or_default();
        let s = self.secret(r, sid)?;
        let stored = self.stored(r, sid);
        if op == "list_secret_versions" {
            let items: Vec<Value> = stored
                .versions
                .iter()
                .rev()
                .map(|v| self.version_view(&s, v, false))
                .collect();
            return Ok(OpOutput::json(
                json!({"versions": items, "total_count": stored.versions.len()}),
            ));
        }
        let id = r.input.param("id").unwrap_or_default();
        let sel = match id {
            CURRENT | PREVIOUS => Selector::Label(id),
            _ => Selector::Id(id),
        };
        let v = stored
            .find(sel)
            .ok_or_else(|| not_found("Secret version", id))?;
        match op {
            "get_secret_version" => {
                self.mark_downloaded(r, sid, &v.id)?;
                Ok(OpOutput::json(self.version_view(&s, v, true)))
            }
            "get_secret_version_metadata" => Ok(OpOutput::json(self.version_view(&s, v, false))),
            _ => {
                let custom = r
                    .input
                    .body
                    .get("version_custom_metadata")
                    .cloned()
                    .unwrap_or(json!({}));
                let mut meta = v.meta.clone();
                meta["version_custom_metadata"] = custom;
                let v = self
                    .versions
                    .set_meta(&r.ctx.sandbox, &r.key(sid), &v.id, meta)
                    .map_err(engine_error)?;
                Ok(OpOutput::json(self.version_view(&s, &v, false)))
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
                    .map(|s| self.render(r, s, false))
                    .collect();
                Ok(OpOutput::json(
                    json!({"total_count": items.len(), "limit": 200, "offset": 0, "secrets": items}),
                ))
            }
            "get_secret" => self.get_secret(r, &id, true),
            "get_secret_metadata" => self.get_secret(r, &id, false),
            "update_secret_metadata" => self.update_metadata(r, &id),
            "delete_secret" => self.drop_secret(r, &id),
            "create_configuration"
            | "list_configurations"
            | "get_configuration"
            | "update_configuration"
            | "delete_configuration" => self.configurations(r, op),
            "create_notifications_registration"
            | "get_notifications_registration"
            | "delete_notifications_registration" => self.registration(r, op),
            "list_secrets_locks"
            | "list_secret_locks"
            | "list_secret_version_locks"
            | "create_secret_locks_bulk"
            | "create_secret_version_locks_bulk"
            | "delete_secret_locks_bulk"
            | "delete_secret_version_locks_bulk" => self.locks(r, op),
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
                let s = self.secret(r, s["id"].as_str().unwrap_or_default())?;
                Ok(OpOutput::json(self.render(r, &s, true)))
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

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
