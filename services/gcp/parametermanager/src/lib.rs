#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_engine_config::{ConfigEngine, ConfigError, Precondition, Put, Revision};
use mcle_engine_crud::CrudEngine;
use mcle_engine_secrets::{SecretsEngine, Selector, VersionState};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const PARAMETER: &str = "gcp_parameter";
const MAX_PAYLOAD: usize = 1 << 20;
const REF: &str = "__REF__(";

/// Parameters are CRUD records; their named versions are revisions of a config-engine item.
/// Rendering substitutes `__REF__("//secretmanager.googleapis.com/...")` with secret payloads.
pub struct ParameterManager {
    crud: CrudEngine,
    config: ConfigEngine,
    secrets: SecretsEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(ParameterManager {
        crud: CrudEngine::new(host),
        config: ConfigEngine::new(host),
        secrets: SecretsEngine::new(host),
        host: host.clone(),
    })
}

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", msg)
}

fn not_found(what: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "NOT_FOUND",
        format!("{what} not found."),
    )
}

fn precondition(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "FAILED_PRECONDITION", msg)
}

fn ts(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

fn valid_id(id: &str) -> bool {
    (1..=63).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn page_size(input: &OpInput) -> usize {
    input
        .query("pageSize")
        .and_then(|s| s.parse().ok())
        .filter(|n: &usize| *n > 0)
        .unwrap_or(100)
        .min(1000)
}

/// One page of `items` from the offset in `pageToken`.
fn paged(items: Vec<Value>, input: &OpInput, field: &str) -> Value {
    let start = input
        .query("pageToken")
        .and_then(|t| t.parse::<usize>().ok())
        .unwrap_or(0)
        .min(items.len());
    let end = (start + page_size(input)).min(items.len());
    let mut out = json!({ field: items[start..end].to_vec() });
    if end < items.len() {
        out["nextPageToken"] = json!(end.to_string());
    }
    out
}

/// Google APIs take a query parameter by its JSON name or its proto name; the Terraform
/// provider sends the latter here.
fn either<'a>(input: &'a OpInput, json: &str, proto: &str) -> Option<&'a str> {
    input.query(json).or_else(|| input.query(proto))
}

/// The list `filter` subset clients use: `labels.k=v`, `labels.k:*`, `name:x`, `disabled=true`,
/// joined with `AND`.
fn filter_matches(filter: Option<&str>, v: &Value) -> bool {
    let Some(f) = filter.map(str::trim).filter(|f| !f.is_empty()) else {
        return true;
    };
    f.split(" AND ").all(|term| {
        let term = term.trim();
        let (field, op, want) = match term.find([':', '=']) {
            Some(i) => (&term[..i], &term[i..=i], term[i + 1..].trim_matches('"')),
            None => return true,
        };
        let got = field.split('.').fold(v, |acc, part| &acc[part]);
        let got = match got {
            Value::String(s) => s.clone(),
            Value::Null => return false,
            other => other.to_string(),
        };
        match op {
            ":" => want == "*" || got.contains(want),
            _ => got == want,
        }
    })
}

/// `field desc` or `field` ordering over string-valued fields.
fn order(items: &mut [Value], order_by: Option<&str>) {
    let Some(o) = order_by.map(str::trim).filter(|o| !o.is_empty()) else {
        return;
    };
    let mut parts = o.split_whitespace();
    let field = parts.next().unwrap_or("name").to_string();
    let desc = parts.next() == Some("desc");
    items.sort_by(|a, b| {
        let c = a[&field].to_string().cmp(&b[&field].to_string());
        if desc {
            c.reverse()
        } else {
            c
        }
    });
}

impl ParameterManager {
    fn parameter_name(input: &OpInput) -> String {
        let p = |k| input.param(k).unwrap_or_default();
        format!(
            "projects/{}/locations/{}/parameters/{}",
            p("projectsId"),
            p("locationsId"),
            p("parametersId")
        )
    }

    fn item_key(name: &str) -> String {
        format!("gcp/{name}")
    }

    fn parameter(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.crud
            .get(&ctx.sandbox, PARAMETER, name)
            .ok_or_else(|| not_found(&format!("Parameter [{name}]")))
    }

    fn render_parameter(rec: &CrudRecord) -> Value {
        let mut v = rec.body.clone();
        v["name"] = json!(rec.id);
        v["createTime"] = json!(ts(rec.created));
        v["updateTime"] = json!(ts(rec.updated));
        v
    }

    fn version_json(param: &str, rev: &Revision, full: bool) -> Value {
        let mut v = json!({
            "name": format!("{param}/versions/{}", rev.meta["id"].as_str().unwrap_or_default()),
            "createTime": rev.meta["created"],
            "updateTime": ts(rev.modified),
            "disabled": rev.meta["disabled"].as_bool().unwrap_or(false),
        });
        if full {
            v["payload"] = json!({"data": rev.value});
        }
        v
    }

    fn find_version(
        &self,
        ctx: &RequestContext,
        param: &str,
        id: &str,
    ) -> Result<Revision, CloudError> {
        self.config
            .get(&ctx.sandbox, &Self::item_key(param))
            .and_then(|item| {
                item.revisions
                    .into_iter()
                    .find(|r| r.meta["id"].as_str() == Some(id))
            })
            .ok_or_else(|| not_found(&format!("Parameter Version [{param}/versions/{id}]")))
    }

    fn check_format(format: &str, data: &[u8]) -> Result<(), CloudError> {
        if data.len() > MAX_PAYLOAD {
            return Err(invalid("Payload exceeds the 1 MiB limit."));
        }
        match format {
            "JSON" => serde_json::from_slice::<Value>(data)
                .map(|_| ())
                .map_err(|e| invalid(format!("Payload is not valid JSON: {e}"))),
            "YAML" => std::str::from_utf8(data)
                .map(|_| ())
                .map_err(|_| invalid("Payload is not valid YAML.")),
            _ => Ok(()),
        }
    }

    /// The payload of the Secret Manager version a reference names.
    fn secret_value(&self, ctx: &RequestContext, reference: &str) -> Result<Vec<u8>, CloudError> {
        let path = reference
            .strip_prefix("//secretmanager.googleapis.com/")
            .ok_or_else(|| invalid(format!("Unsupported reference {reference}.")))?;
        let (secret, version) = path
            .rsplit_once("/versions/")
            .ok_or_else(|| invalid(format!("Reference {reference} names no version.")))?;
        let s = self.secrets.get(&ctx.sandbox, secret);
        let v = match version {
            "latest" => s.find(Selector::Latest),
            n => n.parse().ok().and_then(|n| s.find(Selector::Seq(n))),
        }
        .ok_or_else(|| not_found(&format!("Secret Version [{path}]")))?;
        if v.state != VersionState::Enabled {
            return Err(precondition(format!(
                "Secret Version [{path}] is not in ENABLED state."
            )));
        }
        let data = v
            .payload
            .as_ref()
            .and_then(|p| p["data"].as_str())
            .unwrap_or_default();
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| CloudError::internal("stored secret payload is not base64"))
    }

    fn render(&self, ctx: &RequestContext, raw: &[u8]) -> Result<Vec<u8>, CloudError> {
        let text = String::from_utf8_lossy(raw).into_owned();
        let mut out = Vec::with_capacity(raw.len());
        let mut rest = text.as_str();
        while let Some(i) = rest.find(REF) {
            out.extend_from_slice(&rest.as_bytes()[..i]);
            let after = &rest[i + REF.len()..];
            let end = after
                .find(')')
                .ok_or_else(|| invalid("Unterminated __REF__ in payload."))?;
            let reference = after[..end].trim().trim_matches(['"', '\\']);
            out.extend(self.secret_value(ctx, reference)?);
            rest = &after[end + 1..];
        }
        out.extend_from_slice(rest.as_bytes());
        Ok(out)
    }

    fn parameter_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let b = &input.body;
        match op {
            "projects.locations.parameters.create" => {
                let id = either(input, "parameterId", "parameter_id").unwrap_or_default();
                if !valid_id(id) {
                    return Err(invalid(format!("Invalid parameter id [{id}].")));
                }
                let parent = format!(
                    "projects/{}/locations/{}",
                    input.param("projectsId").unwrap_or_default(),
                    input.param("locationsId").unwrap_or_default()
                );
                // REST clients send enums as numbers.
                let format = match &b["format"] {
                    Value::Number(n) => match n.as_u64() {
                        Some(2) => "YAML",
                        Some(3) => "JSON",
                        _ => "UNFORMATTED",
                    },
                    v => v.as_str().unwrap_or("UNFORMATTED"),
                };
                if !matches!(
                    format,
                    "UNFORMATTED" | "YAML" | "JSON" | "FORMAT_UNSPECIFIED"
                ) {
                    return Err(invalid(format!("Invalid format {format}.")));
                }
                let name = format!("{parent}/parameters/{id}");
                let uid = self.host.ids.hex(16);
                let body = json!({
                    "format": if format == "FORMAT_UNSPECIFIED" { "UNFORMATTED" } else { format },
                    "labels": b["labels"].as_object().cloned().unwrap_or_default(),
                    "kmsKey": b["kmsKey"],
                    "policyMember": {
                        "iamPolicyUidPrincipal": format!("principal://parametermanager.googleapis.com/{parent}/parameters/uid/{uid}"),
                        "iamPolicyNamePrincipal": format!("principal://parametermanager.googleapis.com/{name}"),
                    },
                });
                let t = CrudTarget {
                    id: name.clone(),
                    name: id.to_string(),
                    parent,
                };
                let rec = self.crud.create(sb, PARAMETER, &t, body)?.ok_or_else(|| {
                    err(
                        ErrorKind::AlreadyExists,
                        "ALREADY_EXISTS",
                        format!("Parameter [{name}] already exists."),
                    )
                })?;
                Ok(OpOutput::json(Self::render_parameter(&rec)))
            }
            "projects.locations.parameters.get" => {
                let rec = self.parameter(ctx, &Self::parameter_name(input))?;
                Ok(OpOutput::json(Self::render_parameter(&rec)))
            }
            "projects.locations.parameters.list" => {
                let parent = format!(
                    "projects/{}/locations/{}",
                    input.param("projectsId").unwrap_or_default(),
                    input.param("locationsId").unwrap_or_default()
                );
                let mut items: Vec<Value> = self
                    .crud
                    .list(sb, PARAMETER, &parent)
                    .iter()
                    .filter(|r| r.parent == parent)
                    .map(Self::render_parameter)
                    .filter(|v| filter_matches(input.query("filter"), v))
                    .collect();
                items.sort_by(|a, b| a["name"].to_string().cmp(&b["name"].to_string()));
                order(&mut items, input.query("orderBy"));
                Ok(OpOutput::json(paged(items, input, "parameters")))
            }
            "projects.locations.parameters.patch" => {
                let rec = self.parameter(ctx, &Self::parameter_name(input))?;
                let mask: Vec<&str> = input
                    .query("updateMask")
                    .map(|m| m.split(',').collect())
                    .unwrap_or_else(|| vec!["labels", "kmsKey"]);
                let mut body = rec.body.clone();
                for field in mask {
                    match field {
                        "labels" => body["labels"] = b["labels"].clone(),
                        "kms_key" | "kmsKey" => body["kmsKey"] = b["kmsKey"].clone(),
                        "format" => {
                            return Err(invalid("The format of a parameter cannot be changed."))
                        }
                        other => {
                            return Err(invalid(format!("Unknown field in update mask: {other}")))
                        }
                    }
                }
                let rec = self.crud.replace(sb, rec, body)?;
                Ok(OpOutput::json(Self::render_parameter(&rec)))
            }
            _ => {
                let name = Self::parameter_name(input);
                self.parameter(ctx, &name)?;
                if self
                    .config
                    .get(sb, &Self::item_key(&name))
                    .is_some_and(|i| !i.revisions.is_empty())
                {
                    return Err(precondition(format!(
                        "Parameter [{name}] has versions; delete them first."
                    )));
                }
                self.crud.delete(sb, PARAMETER, &name);
                self.config.purge(sb, &Self::item_key(&name));
                Ok(OpOutput::json(json!({})))
            }
        }
    }

    fn version_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let param = Self::parameter_name(input);
        let rec = self.parameter(ctx, &param)?;
        let key = Self::item_key(&param);
        let vid = input.param("versionsId").unwrap_or_default();
        let b = &input.body;
        let out = match op.rsplit('.').next().unwrap_or_default() {
            "create" => {
                let id =
                    either(input, "parameterVersionId", "parameter_version_id").unwrap_or_default();
                if !valid_id(id) {
                    return Err(invalid(format!("Invalid parameter version id [{id}].")));
                }
                if self.find_version(ctx, &param, id).is_ok() {
                    return Err(err(
                        ErrorKind::AlreadyExists,
                        "ALREADY_EXISTS",
                        format!("Parameter Version [{param}/versions/{id}] already exists."),
                    ));
                }
                let data = b["payload"]["data"].as_str().unwrap_or_default();
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(|_| invalid("Invalid value at 'payload.data': not valid base64."))?;
                Self::check_format(rec.body["format"].as_str().unwrap_or("UNFORMATTED"), &raw)?;
                let now = ts(self.host.clock.now());
                let put = Put {
                    value: data.to_string(),
                    content_type: None,
                    tags: Default::default(),
                    meta: json!({
                        "id": id,
                        "disabled": b["disabled"].as_bool().unwrap_or(false),
                        "created": now,
                    }),
                };
                let rev = self
                    .config
                    .put(sb, &key, put, Precondition::Any, None)
                    .map_err(|e| CloudError::internal(format!("{e:?}")))?;
                Self::version_json(&param, &rev, true)
            }
            "get" => {
                let rev = self.find_version(ctx, &param, vid)?;
                let full = !matches!(input.query("view"), Some("BASIC" | "1"));
                Self::version_json(&param, &rev, full)
            }
            "list" => {
                let mut items: Vec<Value> = self
                    .config
                    .get(sb, &key)
                    .map(|i| i.revisions)
                    .unwrap_or_default()
                    .iter()
                    .map(|r| Self::version_json(&param, r, false))
                    .filter(|v| filter_matches(input.query("filter"), v))
                    .collect();
                order(&mut items, input.query("orderBy"));
                paged(items, input, "parameterVersions")
            }
            "patch" => {
                let rev = self.find_version(ctx, &param, vid)?;
                let mask = either(input, "updateMask", "update_mask").unwrap_or("disabled");
                if mask.split(',').any(|f| f != "disabled") {
                    return Err(invalid(format!(
                        "Only `disabled` can be updated, not {mask}."
                    )));
                }
                let disabled = b["disabled"].as_bool().unwrap_or(false);
                let now = self.host.clock.now();
                let rev = self
                    .config
                    .edit_version(sb, &key, rev.version, |r| {
                        r.meta["disabled"] = json!(disabled);
                        r.modified = now;
                    })
                    .map_err(|e| CloudError::internal(format!("{e:?}")))?;
                Self::version_json(&param, &rev, false)
            }
            "delete" => {
                let rev = self.find_version(ctx, &param, vid)?;
                self.config
                    .drop_version(sb, &key, rev.version)
                    .map_err(|e: ConfigError| CloudError::internal(format!("{e:?}")))?;
                json!({})
            }
            _ => {
                let rev = self.find_version(ctx, &param, vid)?;
                if rev.meta["disabled"].as_bool() == Some(true) {
                    return Err(precondition(format!(
                        "Parameter Version [{param}/versions/{vid}] is disabled."
                    )));
                }
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(&rev.value)
                    .map_err(|_| CloudError::internal("stored payload is not base64"))?;
                let rendered = self.render(ctx, &raw)?;
                json!({
                    "parameterVersion": format!("{param}/versions/{vid}"),
                    "payload": {"data": rev.value},
                    "renderedPayload": base64::engine::general_purpose::STANDARD.encode(rendered),
                })
            }
        };
        Ok(OpOutput::json(out))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for ParameterManager {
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
        if meta
            .name
            .starts_with("projects.locations.parameters.versions.")
        {
            return self.version_op(ctx, meta.name, &input);
        }
        if meta.name.starts_with("projects.locations.parameters.") {
            return self.parameter_op(ctx, meta.name, &input);
        }
        Err(CloudError::not_implemented("parametermanager", meta.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters() {
        let v = json!({"name": "projects/p/locations/global/parameters/app", "labels": {"env": "dev"}, "disabled": true});
        assert!(filter_matches(Some("labels.env=dev"), &v));
        assert!(filter_matches(Some("labels.env:* AND name:app"), &v));
        assert!(!filter_matches(Some("labels.env=prod"), &v));
        assert!(filter_matches(Some("disabled=true"), &v));
        assert!(valid_id("a-b_1") && !valid_id("a/b") && !valid_id(""));
    }
}
