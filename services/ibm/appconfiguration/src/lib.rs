#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_config::{ConfigEngine, Precondition, Put};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::macros::format_description;

/// Environments, collections, segments, features and properties of an App Configuration
/// instance, each a config-engine item whose revisions keep its history. Features and
/// properties exist in every environment; their values and state are per environment.
pub struct AppConfiguration {
    config: ConfigEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(AppConfiguration {
        config: ConfigEngine::new(host),
        host: host.clone(),
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Environment,
    Collection,
    Segment,
    Feature,
    Property,
}

impl Kind {
    fn plural(self) -> &'static str {
        match self {
            Kind::Environment => "environments",
            Kind::Collection => "collections",
            Kind::Segment => "segments",
            Kind::Feature => "features",
            Kind::Property => "properties",
        }
    }
    fn id_field(self) -> &'static str {
        match self {
            Kind::Environment => "environment_id",
            Kind::Collection => "collection_id",
            Kind::Segment => "segment_id",
            Kind::Feature => "feature_id",
            Kind::Property => "property_id",
        }
    }
    fn noun(self) -> &'static str {
        match self {
            Kind::Environment => "Environment",
            Kind::Collection => "Collection",
            Kind::Segment => "Segment",
            Kind::Feature => "Feature",
            Kind::Property => "Property",
        }
    }
    fn per_env(self) -> bool {
        matches!(self, Kind::Feature | Kind::Property)
    }
}

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "bad_request", msg)
}

fn not_found(kind: Kind, id: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "not_found",
        format!("{} with id '{id}' not found.", kind.noun()),
    )
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Checks that a value fits the feature or property type (and string format).
fn check_value(ty: &str, format: Option<&str>, v: &Value, field: &str) -> Result<(), CloudError> {
    let ok = match (ty, format.unwrap_or("TEXT")) {
        ("BOOLEAN", _) => v.is_boolean(),
        ("NUMERIC", _) => v.is_number(),
        ("STRING", "TEXT") => v.is_string(),
        ("STRING", "JSON") => v.is_object() || v.is_array(),
        ("STRING", "YAML") => v.is_string(),
        _ => return Err(invalid(format!("Invalid type '{ty}' or format."))),
    };
    if ok || (field != "enabled_value" && v.as_str() == Some("$default")) {
        Ok(())
    } else {
        Err(invalid(format!("'{field}' does not match type {ty}.")))
    }
}

const OPERATORS: [&str; 12] = [
    "is",
    "isNot",
    "contains",
    "notContains",
    "startsWith",
    "notStartsWith",
    "endsWith",
    "notEndsWith",
    "greaterThan",
    "greaterThanEquals",
    "lesserThan",
    "lesserThanEquals",
];

fn check_segment_rules(rules: &Value) -> Result<(), CloudError> {
    let ok = rules.as_array().is_some_and(|rules| {
        !rules.is_empty()
            && rules.iter().all(|r| {
                r["attribute_name"].as_str().is_some_and(|a| !a.is_empty())
                    && r["operator"]
                        .as_str()
                        .is_some_and(|o| OPERATORS.contains(&o))
                    && r["values"]
                        .as_array()
                        .is_some_and(|v| !v.is_empty() && v.iter().all(Value::is_string))
            })
    });
    if ok {
        Ok(())
    } else {
        Err(invalid(
            "'rules' needs an attribute_name, a supported operator and string values.",
        ))
    }
}

fn check_percentage(v: &Value) -> Result<(), CloudError> {
    if v.is_null() || v.as_u64().is_some_and(|p| p <= 100) {
        Ok(())
    } else {
        Err(invalid("'rollout_percentage' must be from 0 to 100."))
    }
}

/// Feature settings that are checked the same way on create and update.
fn check_rollout(b: &Value) -> Result<(), CloudError> {
    check_percentage(&b["rollout_percentage"])?;
    for rule in b["segment_rules"].as_array().into_iter().flatten() {
        // A rule may inherit the feature's percentage with "$default".
        if rule["rollout_percentage"] != "$default" {
            check_percentage(&rule["rollout_percentage"])?;
        }
    }
    if !(b["enabled"].is_null() || b["enabled"].is_boolean()) {
        return Err(invalid("'enabled' must be a boolean."));
    }
    let manual = |v: &Value| v.is_null() || v == "MANUAL";
    if !manual(&b["rollout_type"]) || !b["rollout_configuration"].is_null() {
        return Err(invalid("Only the MANUAL rollout type is supported."));
    }
    Ok(())
}

/// Rejects fields of the wrong JSON type, which would be stored and break later reads.
fn check_fields(b: &Value) -> Result<(), CloudError> {
    for f in ["name", "description", "tags", "color_code"] {
        if !(b[f].is_null() || b[f].is_string()) {
            return Err(invalid(format!("'{f}' must be a string.")));
        }
    }
    for f in ["segment_rules", "collections"] {
        let objects = |a: &Vec<Value>| a.iter().all(Value::is_object);
        if !(b[f].is_null() || b[f].as_array().is_some_and(objects)) {
            return Err(invalid(format!("'{f}' must be a list of objects.")));
        }
    }
    let mut rules = b["segment_rules"].as_array().into_iter().flatten();
    if rules.any(|r| !(r["order"].is_null() || r["order"].is_u64())) {
        return Err(invalid("'order' must be an integer."));
    }
    Ok(())
}

/// Percent-encodes a query value for a paging link.
fn encode(v: &str) -> String {
    v.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b',' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

struct Req<'a> {
    input: &'a OpInput,
    guid: String,
    base: String,
}

impl Req<'_> {
    fn q(&self, name: &str) -> Option<&str> {
        self.input.query(name).filter(|s| !s.is_empty())
    }
    fn env(&self) -> &str {
        self.input.param("environment_id").unwrap_or_default()
    }
}

impl AppConfiguration {
    fn now(&self) -> String {
        self.host
            .clock
            .now()
            .format(format_description!(
                "[year]-[month]-[day]T[hour]:[minute]:[second]Z"
            ))
            .unwrap_or_default()
    }

    fn key(guid: &str, kind: Kind, env: &str, id: &str) -> String {
        let scope = if kind.per_env() { env } else { "-" };
        format!("ibm/{guid}|{}|{scope}|{id}", kind.plural())
    }

    fn read(
        &self,
        ctx: &RequestContext,
        guid: &str,
        kind: Kind,
        env: &str,
        id: &str,
    ) -> Option<Value> {
        self.config
            .get(&ctx.sandbox, &Self::key(guid, kind, env, id))
            .and_then(|i| i.current().cloned())
            .and_then(|r| serde_json::from_str(&r.value).ok())
    }

    fn write(
        &self,
        ctx: &RequestContext,
        guid: &str,
        kind: Kind,
        env: &str,
        doc: &Value,
    ) -> Result<(), CloudError> {
        let id = doc[kind.id_field()].as_str().unwrap_or_default();
        let put = Put {
            value: doc.to_string(),
            ..Put::default()
        };
        self.config
            .put(
                &ctx.sandbox,
                &Self::key(guid, kind, env, id),
                put,
                Precondition::Any,
                Some(50),
            )
            .map(|_| ())
            .map_err(|e| CloudError::internal(format!("{e:?}")))
    }

    fn remove(&self, ctx: &RequestContext, guid: &str, kind: Kind, env: &str, id: &str) {
        self.config
            .purge(&ctx.sandbox, &Self::key(guid, kind, env, id));
    }

    fn all(&self, ctx: &RequestContext, guid: &str, kind: Kind, env: &str) -> Vec<Value> {
        let scope = if kind.per_env() { env } else { "-" };
        self.config
            .list(
                &ctx.sandbox,
                &format!("ibm/{guid}|{}|{scope}|", kind.plural()),
            )
            .into_iter()
            .filter_map(|(_, i)| {
                i.current()
                    .and_then(|r| serde_json::from_str(&r.value).ok())
            })
            .collect()
    }

    fn env_ids(&self, ctx: &RequestContext, guid: &str) -> Vec<String> {
        self.all(ctx, guid, Kind::Environment, "-")
            .iter()
            .filter_map(|e| e["environment_id"].as_str().map(str::to_string))
            .collect()
    }

    /// A new instance starts with the `dev` environment.
    fn bootstrap(&self, ctx: &RequestContext, r: &Req) -> Result<(), CloudError> {
        let marker = format!("ibm/{}|meta|-|init", r.guid);
        if self.config.get(&ctx.sandbox, &marker).is_some() {
            return Ok(());
        }
        let now = self.now();
        self.write(
            ctx,
            &r.guid,
            Kind::Environment,
            "-",
            &json!({"name": "Dev", "environment_id": "dev", "description": "Environment created on instance creation", "tags": "", "color_code": "#FDD13A", "created_time": now, "updated_time": now}),
        )?;
        let _ = self.config.put(
            &ctx.sandbox,
            &marker,
            Put::default(),
            Precondition::Any,
            None,
        );
        Ok(())
    }

    fn href(&self, r: &Req, kind: Kind, env: &str, id: &str) -> String {
        if kind.per_env() {
            format!("{}/environments/{env}/{}/{id}", r.base, kind.plural())
        } else {
            format!("{}/{}/{id}", r.base, kind.plural())
        }
    }

    fn view(&self, r: &Req, kind: Kind, env: &str, doc: &Value) -> Value {
        let mut v = doc.clone();
        let id = doc[kind.id_field()].as_str().unwrap_or_default();
        v["href"] = json!(self.href(r, kind, env, id));
        if kind.per_env() {
            v["segment_exists"] = json!(doc["segment_rules"]
                .as_array()
                .is_some_and(|a| !a.is_empty()));
        }
        v
    }

    fn require(
        &self,
        ctx: &RequestContext,
        r: &Req,
        kind: Kind,
        env: &str,
        id: &str,
    ) -> Result<Value, CloudError> {
        if kind.per_env()
            && self
                .read(ctx, &r.guid, Kind::Environment, "-", env)
                .is_none()
        {
            return Err(not_found(Kind::Environment, env));
        }
        self.read(ctx, &r.guid, kind, env, id)
            .ok_or_else(|| not_found(kind, id))
    }

    fn check_refs(&self, ctx: &RequestContext, r: &Req, doc: &Value) -> Result<(), CloudError> {
        for c in doc["collections"].as_array().into_iter().flatten() {
            let id = c["collection_id"].as_str().unwrap_or_default();
            if self.read(ctx, &r.guid, Kind::Collection, "-", id).is_none() {
                return Err(not_found(Kind::Collection, id));
            }
        }
        for rule in doc["segment_rules"].as_array().into_iter().flatten() {
            for seg in rule["rules"].as_array().into_iter().flatten() {
                for id in seg["segments"].as_array().into_iter().flatten() {
                    let id = id.as_str().unwrap_or_default();
                    if self.read(ctx, &r.guid, Kind::Segment, "-", id).is_none() {
                        return Err(not_found(Kind::Segment, id));
                    }
                }
            }
        }
        Ok(())
    }

    /// Fills in defaults and checks a feature or property document.
    fn normalize(
        &self,
        ctx: &RequestContext,
        r: &Req,
        kind: Kind,
        b: &Value,
    ) -> Result<Value, CloudError> {
        check_fields(b)?;
        let ty = b["type"].as_str().unwrap_or_default();
        let format = b["format"].as_str().or((ty == "STRING").then_some("TEXT"));
        let mut doc = json!({
            "name": b["name"],
            kind.id_field(): b[kind.id_field()],
            "description": b["description"].as_str().unwrap_or_default(),
            "type": ty,
            "tags": b["tags"].as_str().unwrap_or_default(),
            "segment_rules": b["segment_rules"].as_array().cloned().unwrap_or_default(),
            "collections": b["collections"].as_array().cloned().unwrap_or_default(),
        });
        if let Some(f) = format {
            doc["format"] = json!(f);
        }
        let values: &[&str] = if kind == Kind::Feature {
            &["enabled_value", "disabled_value"]
        } else {
            &["value"]
        };
        for f in values {
            if b[*f].is_null() {
                return Err(invalid(format!("'{f}' is required.")));
            }
            check_value(ty, format, &b[*f], f)?;
            doc[*f] = b[*f].clone();
        }
        for rule in doc["segment_rules"].as_array().into_iter().flatten() {
            check_value(ty, format, &rule["value"], "segment_rules.value")?;
        }
        if kind == Kind::Feature {
            check_rollout(b)?;
            doc["enabled"] = json!(b["enabled"].as_bool().unwrap_or(false));
            doc["rollout_percentage"] = json!(b["rollout_percentage"].as_u64().unwrap_or(100));
            doc["rollout_type"] = json!("MANUAL");
        }
        self.check_refs(ctx, r, &doc)?;
        Ok(doc)
    }

    fn list(&self, ctx: &RequestContext, r: &Req, kind: Kind) -> Result<Value, CloudError> {
        let env = r.env().to_string();
        if kind.per_env()
            && self
                .read(ctx, &r.guid, Kind::Environment, "-", &env)
                .is_none()
        {
            return Err(not_found(Kind::Environment, &env));
        }
        let list = |name: &str| -> Vec<&str> {
            r.q(name)
                .map(|t| t.split(',').collect())
                .unwrap_or_default()
        };
        let (tags, colls, segs) = (list("tags"), list("collections"), list("segments"));
        // Collections can be narrowed to those holding given features or properties.
        let mut holding: Vec<(Kind, Vec<&str>)> = vec![];
        if kind == Kind::Collection {
            for (name, k) in [("features", Kind::Feature), ("properties", Kind::Property)] {
                if r.q(name).is_some() {
                    holding.push((k, list(name)));
                }
            }
        }
        let held: Vec<Vec<String>> = holding
            .iter()
            .map(|(k, ids)| {
                self.env_ids(ctx, &r.guid)
                    .iter()
                    .flat_map(|e| self.all(ctx, &r.guid, *k, e))
                    .filter(|d| ids.contains(&d[k.id_field()].as_str().unwrap_or_default()))
                    .flat_map(|d| d["collections"].as_array().cloned().unwrap_or_default())
                    .filter_map(|c| c["collection_id"].as_str().map(str::to_string))
                    .collect()
            })
            .collect();
        let number = |name: &str, default: usize, min: usize| -> Result<usize, CloudError> {
            match r.q(name) {
                None => Ok(default),
                Some(v) => v
                    .parse()
                    .ok()
                    .filter(|n| *n >= min)
                    .ok_or_else(|| invalid(format!("Invalid {name} '{v}'."))),
            }
        };
        let limit = number("limit", 10, 1)?.min(1000);
        let sort = match r.q("sort").unwrap_or("name") {
            "id" => kind.id_field(),
            s @ ("name" | "created_time" | "updated_time") => s,
            s => return Err(invalid(format!("Invalid sort '{s}'."))),
        };
        let search = r.q("search").map(str::to_ascii_lowercase);
        let mut items: Vec<Value> =
            self.all(ctx, &r.guid, kind, &env)
                .into_iter()
                .filter(|d| {
                    let dtags = d["tags"].as_str().unwrap_or_default();
                    tags.is_empty()
                        || tags
                            .iter()
                            .any(|t| dtags.split(',').any(|x| x.trim() == *t))
                })
                .filter(|d| {
                    colls.is_empty()
                        || d["collections"].as_array().into_iter().flatten().any(|c| {
                            colls.contains(&c["collection_id"].as_str().unwrap_or_default())
                        })
                })
                .filter(|d| {
                    segs.is_empty()
                        || d["segment_rules"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .flat_map(|rule| rule["rules"].as_array().into_iter().flatten())
                            .flat_map(|rule| rule["segments"].as_array().into_iter().flatten())
                            .any(|s| segs.contains(&s.as_str().unwrap_or_default()))
                })
                .filter(|d| {
                    held.iter().all(|ids| {
                        ids.iter()
                            .any(|c| Some(c.as_str()) == d["collection_id"].as_str())
                    })
                })
                .filter(|d| {
                    search.as_ref().is_none_or(|s| {
                        [kind.id_field(), "name", "tags"].iter().any(|f| {
                            d[*f]
                                .as_str()
                                .unwrap_or_default()
                                .to_ascii_lowercase()
                                .contains(s)
                        })
                    })
                })
                .collect();
        let total = items.len();
        let offset = number("offset", 0, 0)?.min(total);
        items.sort_by(|a, b| {
            let key = |d: &Value| {
                (
                    d[sort].as_str().unwrap_or_default().to_string(),
                    d[kind.id_field()].as_str().unwrap_or_default().to_string(),
                )
            };
            key(a).cmp(&key(b))
        });
        let expand = r.q("expand") == Some("true");
        let include = list("include");
        let page: Vec<Value> = items
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|d| {
                let mut v = self.view(r, kind, &env, &d);
                self.decorate(ctx, r, kind, &mut v, expand, &include);
                v
            })
            .collect();
        let path = if kind.per_env() {
            format!("{}/environments/{env}/{}", r.base, kind.plural())
        } else {
            format!("{}/{}", r.base, kind.plural())
        };
        // Links keep the filters, so that following one lists the same set.
        let filters: String = [
            "tags",
            "collections",
            "segments",
            "features",
            "properties",
            "search",
            "sort",
            "expand",
            "include",
        ]
        .iter()
        .filter_map(|name| r.q(name).map(|v| format!("&{name}={}", encode(v))))
        .collect();
        let link = |o: usize| json!({"href": format!("{path}?limit={limit}&offset={o}{filters}")});
        let mut out = json!({
            kind.plural(): page,
            "limit": limit,
            "offset": offset,
            "total_count": total,
            "first": link(0),
            "last": link(if total == 0 { 0 } else { (total - 1) / limit * limit }),
        });
        if offset + limit < total {
            out["next"] = link(offset + limit);
        }
        if offset > 0 {
            out["previous"] = link(offset.saturating_sub(limit));
        }
        Ok(out)
    }

    /// Adds the counts and member lists that `expand` and `include` ask for.
    fn decorate(
        &self,
        ctx: &RequestContext,
        r: &Req,
        kind: Kind,
        v: &mut Value,
        expand: bool,
        include: &[&str],
    ) {
        let id = v[kind.id_field()].as_str().unwrap_or_default().to_string();
        let first_env = self
            .env_ids(ctx, &r.guid)
            .into_iter()
            .next()
            .unwrap_or_default();
        let members = |k: Kind, env: &str| -> Vec<Value> {
            self.all(ctx, &r.guid, k, env)
                .into_iter()
                .filter(|d| match kind {
                    Kind::Collection => d["collections"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|c| c["collection_id"] == id.as_str()),
                    Kind::Segment => d["segment_rules"]
                        .to_string()
                        .contains(&format!("\"{id}\"")),
                    _ => true,
                })
                .map(|d| json!({k.id_field(): d[k.id_field()], "name": d["name"]}))
                .collect()
        };
        let env = if kind == Kind::Environment {
            id.clone()
        } else {
            first_env
        };
        if kind.per_env() {
            if include.contains(&"collections") {
                for c in v["collections"].as_array_mut().into_iter().flatten() {
                    let id = c["collection_id"].as_str().unwrap_or_default().to_string();
                    if let Some(found) = self.read(ctx, &r.guid, Kind::Collection, "-", &id) {
                        c["name"] = found["name"].clone();
                    }
                }
            }
            return;
        }
        let features = members(Kind::Feature, &env);
        let properties = members(Kind::Property, &env);
        if kind == Kind::Collection && expand {
            v["features_count"] = json!(features.len());
            v["properties_count"] = json!(properties.len());
        }
        if include.contains(&"features") {
            v["features"] = json!(features);
        }
        if include.contains(&"properties") {
            v["properties"] = json!(properties);
        }
    }

    fn create(&self, ctx: &RequestContext, r: &Req, kind: Kind) -> Result<OpOutput, CloudError> {
        let b = &r.input.body;
        check_fields(b)?;
        let id = b[kind.id_field()].as_str().unwrap_or_default().to_string();
        if !valid_id(&id) {
            return Err(invalid(format!("Invalid {}.", kind.id_field())));
        }
        if b["name"].as_str().is_none_or(str::is_empty) {
            return Err(invalid("'name' is required."));
        }
        let env = r.env().to_string();
        let exists = if kind.per_env() {
            if self
                .read(ctx, &r.guid, Kind::Environment, "-", &env)
                .is_none()
            {
                return Err(not_found(Kind::Environment, &env));
            }
            self.read(ctx, &r.guid, kind, &env, &id).is_some()
        } else {
            self.read(ctx, &r.guid, kind, "-", &id).is_some()
        };
        if exists {
            return Err(err(
                ErrorKind::Conflict,
                "conflict",
                format!("{} with id '{id}' already exists.", kind.noun()),
            ));
        }
        let now = self.now();
        let mut doc = match kind {
            Kind::Feature | Kind::Property => self.normalize(ctx, r, kind, b)?,
            Kind::Segment => {
                check_segment_rules(&b["rules"])?;
                let rules = b["rules"].clone();
                json!({"name": b["name"], "segment_id": id, "description": b["description"].as_str().unwrap_or_default(), "tags": b["tags"].as_str().unwrap_or_default(), "rules": rules})
            }
            Kind::Environment => {
                json!({"name": b["name"], "environment_id": id, "description": b["description"].as_str().unwrap_or_default(), "tags": b["tags"].as_str().unwrap_or_default(), "color_code": b["color_code"].as_str().unwrap_or_default()})
            }
            Kind::Collection => {
                json!({"name": b["name"], "collection_id": id, "description": b["description"].as_str().unwrap_or_default(), "tags": b["tags"].as_str().unwrap_or_default()})
            }
        };
        doc["created_time"] = json!(now);
        doc["updated_time"] = json!(now);
        match kind {
            Kind::Feature | Kind::Property => {
                for e in self.env_ids(ctx, &r.guid) {
                    let mut copy = doc.clone();
                    if kind == Kind::Feature && e != env {
                        copy["enabled"] = json!(false);
                    }
                    self.write(ctx, &r.guid, kind, &e, &copy)?;
                }
            }
            Kind::Environment => {
                if let Some(src) = self.env_ids(ctx, &r.guid).into_iter().next() {
                    for k in [Kind::Feature, Kind::Property] {
                        for mut d in self.all(ctx, &r.guid, k, &src) {
                            if k == Kind::Feature {
                                d["enabled"] = json!(false);
                            }
                            d["segment_rules"] = json!([]);
                            self.write(ctx, &r.guid, k, &id, &d)?;
                        }
                    }
                }
                self.write(ctx, &r.guid, kind, "-", &doc)?;
            }
            _ => self.write(ctx, &r.guid, kind, "-", &doc)?,
        }
        Ok(OpOutput::json_status(201, self.view(r, kind, &env, &doc)))
    }

    fn update(
        &self,
        ctx: &RequestContext,
        r: &Req,
        kind: Kind,
        id: &str,
        patch: bool,
    ) -> Result<OpOutput, CloudError> {
        let env = r.env().to_string();
        let cur = self.require(ctx, r, kind, &env, id)?;
        let b = &r.input.body;
        check_fields(b)?;
        let mut doc = cur.clone();
        let common = ["name", "description", "tags"];
        for f in common {
            if !b[f].is_null() {
                doc[f] = b[f].clone();
            }
        }
        match kind {
            Kind::Environment if !b["color_code"].is_null() => {
                doc["color_code"] = b["color_code"].clone()
            }
            Kind::Segment if !b["rules"].is_null() => {
                check_segment_rules(&b["rules"])?;
                doc["rules"] = b["rules"].clone()
            }
            Kind::Feature | Kind::Property => {
                if !b["type"].is_null() && b["type"] != cur["type"] {
                    return Err(invalid(
                        "The type of a feature or property cannot be changed.",
                    ));
                }
                let ty = cur["type"].as_str().unwrap_or_default().to_string();
                let format = cur["format"].as_str().map(str::to_string);
                let mut fields = vec!["segment_rules"];
                fields.extend(if kind == Kind::Feature {
                    check_rollout(b)?;
                    ["enabled_value", "disabled_value", "rollout_percentage"].as_slice()
                } else {
                    ["value"].as_slice()
                });
                if !patch {
                    fields.push("collections");
                    if kind == Kind::Feature {
                        fields.push("enabled");
                    }
                }
                for f in fields {
                    if b[f].is_null() {
                        continue;
                    }
                    if f.ends_with("value") {
                        check_value(&ty, format.as_deref(), &b[f], f)?;
                    }
                    if f == "segment_rules" {
                        for rule in b[f].as_array().into_iter().flatten() {
                            check_value(
                                &ty,
                                format.as_deref(),
                                &rule["value"],
                                "segment_rules.value",
                            )?;
                        }
                    }
                    doc[f] = b[f].clone();
                }
                self.check_refs(ctx, r, &doc)?;
            }
            _ => {}
        }
        doc["updated_time"] = json!(self.now());
        if kind.per_env() {
            for e in self.env_ids(ctx, &r.guid) {
                if e == env {
                    continue;
                }
                if let Some(mut other) = self.read(ctx, &r.guid, kind, &e, id) {
                    for f in ["name", "description", "tags", "collections"] {
                        other[f] = doc[f].clone();
                    }
                    other["updated_time"] = doc["updated_time"].clone();
                    self.write(ctx, &r.guid, kind, &e, &other)?;
                }
            }
        }
        self.write(ctx, &r.guid, kind, &env, &doc)?;
        Ok(OpOutput::json(self.view(r, kind, &env, &doc)))
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        r: &Req,
        kind: Kind,
        id: &str,
    ) -> Result<OpOutput, CloudError> {
        let env = r.env().to_string();
        self.require(ctx, r, kind, &env, id)?;
        match kind {
            Kind::Feature | Kind::Property => {
                for e in self.env_ids(ctx, &r.guid) {
                    self.remove(ctx, &r.guid, kind, &e, id);
                }
            }
            Kind::Environment => {
                for k in [Kind::Feature, Kind::Property] {
                    for d in self.all(ctx, &r.guid, k, id) {
                        self.remove(
                            ctx,
                            &r.guid,
                            k,
                            id,
                            d[k.id_field()].as_str().unwrap_or_default(),
                        );
                    }
                }
                self.remove(ctx, &r.guid, kind, "-", id);
            }
            Kind::Segment => {
                let used = self.env_ids(ctx, &r.guid).iter().any(|e| {
                    [Kind::Feature, Kind::Property].iter().any(|k| {
                        self.all(ctx, &r.guid, *k, e).iter().any(|d| {
                            d["segment_rules"]
                                .to_string()
                                .contains(&format!("\"{id}\""))
                        })
                    })
                });
                if used {
                    return Err(invalid(format!(
                        "Segment '{id}' is in use by a feature or property."
                    )));
                }
                self.remove(ctx, &r.guid, kind, "-", id);
            }
            Kind::Collection => {
                for e in self.env_ids(ctx, &r.guid) {
                    for k in [Kind::Feature, Kind::Property] {
                        for mut d in self.all(ctx, &r.guid, k, &e) {
                            let before = d["collections"].as_array().map_or(0, Vec::len);
                            if let Some(a) = d["collections"].as_array_mut() {
                                a.retain(|c| c["collection_id"] != id);
                                if a.len() != before {
                                    self.write(ctx, &r.guid, k, &e, &d)?;
                                }
                            }
                        }
                    }
                }
                self.remove(ctx, &r.guid, kind, "-", id);
            }
        }
        Ok(OpOutput::empty(204))
    }

    /// The document the client SDKs fetch: one environment's features and properties, the
    /// collections, and the segments.
    fn sdk_config(&self, ctx: &RequestContext, r: &Req) -> Result<OpOutput, CloudError> {
        let collection = r.q("collection_id");
        if let Some(c) = collection {
            if self.read(ctx, &r.guid, Kind::Collection, "-", c).is_none() {
                return Err(not_found(Kind::Collection, c));
            }
        }
        let in_collection = |d: &Value| {
            collection.is_none_or(|c| {
                d["collections"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|x| x["collection_id"] == c)
            })
        };
        let strip = |mut d: Value| {
            if let Some(m) = d.as_object_mut() {
                m.retain(|k, _| {
                    !matches!(
                        k.as_str(),
                        "created_time" | "updated_time" | "description" | "tags"
                    )
                });
            }
            d
        };
        let envs: Vec<Value> = self
            .all(ctx, &r.guid, Kind::Environment, "-")
            .into_iter()
            .filter(|e| r.q("environment_id").is_none_or(|want| e["environment_id"] == want))
            .map(|e| {
                let id = e["environment_id"].as_str().unwrap_or_default();
                let pick = |k: Kind| -> Vec<Value> {
                    self.all(ctx, &r.guid, k, id)
                        .into_iter()
                        .filter(|d| in_collection(d))
                        .map(strip)
                        .collect()
                };
                json!({"name": e["name"], "environment_id": id, "features": pick(Kind::Feature), "properties": pick(Kind::Property)})
            })
            .collect();
        let collections: Vec<Value> = self
            .all(ctx, &r.guid, Kind::Collection, "-")
            .into_iter()
            .filter(|c| collection.is_none_or(|want| c["collection_id"] == want))
            .map(|c| json!({"name": c["name"], "collection_id": c["collection_id"]}))
            .collect();
        let segments: Vec<Value> = self
            .all(ctx, &r.guid, Kind::Segment, "-")
            .into_iter()
            .map(|s| json!({"name": s["name"], "segment_id": s["segment_id"], "rules": s["rules"]}))
            .collect();
        Ok(OpOutput::json(json!({
            "environments": envs,
            "collections": collections,
            "segments": segments,
        })))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let guid = input.param("guid").unwrap_or_default().to_string();
        let host = input
            .header("host")
            .unwrap_or("us-south.apprapp.cloud.ibm.com");
        let r = Req {
            input,
            base: format!("https://{host}/apprapp/feature/v1/instances/{guid}"),
            guid,
        };
        self.bootstrap(ctx, &r)?;
        if op == "get_config" {
            return self.sdk_config(ctx, &r);
        }
        let (verb, noun) = op.split_once('_').unwrap_or((op, ""));
        let noun = noun.trim_end_matches("_values");
        let kind = match noun {
            "environments" | "environment" => Kind::Environment,
            "collections" | "collection" => Kind::Collection,
            "segments" | "segment" => Kind::Segment,
            "features" | "feature" => Kind::Feature,
            _ => Kind::Property,
        };
        let id = input.param(kind.id_field()).unwrap_or_default().to_string();
        match verb {
            "list" => self.list(ctx, &r, kind).map(OpOutput::json),
            "create" => self.create(ctx, &r, kind),
            "get" => {
                let env = r.env().to_string();
                let doc = self.require(ctx, &r, kind, &env, &id)?;
                let mut v = self.view(&r, kind, &env, &doc);
                let include: Vec<&str> = r
                    .q("include")
                    .map(|t| t.split(',').collect())
                    .unwrap_or_default();
                self.decorate(
                    ctx,
                    &r,
                    kind,
                    &mut v,
                    r.q("expand") == Some("true"),
                    &include,
                );
                Ok(OpOutput::json(v))
            }
            "update" => self.update(ctx, &r, kind, &id, op.ends_with("_values")),
            "toggle" => {
                let enabled = input.body["enabled"]
                    .as_bool()
                    .ok_or_else(|| invalid("'enabled' is required."))?;
                let env = r.env().to_string();
                let mut doc = self.require(ctx, &r, kind, &env, &id)?;
                doc["enabled"] = json!(enabled);
                doc["updated_time"] = json!(self.now());
                self.write(ctx, &r.guid, kind, &env, &doc)?;
                Ok(OpOutput::json(self.view(&r, kind, &env, &doc)))
            }
            _ => self.delete(ctx, &r, kind, &id),
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for AppConfiguration {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_types() {
        assert!(check_value("BOOLEAN", None, &json!(true), "enabled_value").is_ok());
        assert!(check_value("BOOLEAN", None, &json!("x"), "enabled_value").is_err());
        assert!(check_value("STRING", Some("JSON"), &json!({"a": 1}), "value").is_ok());
        assert!(check_value("NUMERIC", None, &json!("$default"), "segment_rules.value").is_ok());
        assert!(valid_id("dev-1") && !valid_id("a b"));
    }
}
