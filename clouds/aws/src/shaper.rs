//! Generic L1 CRUD shaping for AWS protocols. Service quirks come from `[crud.resources.*]`
//! hints in `service.toml` (any hint may be scoped to one operation as `<hint>.<Op>`) and from
//! spec-derived hints (`xml.*`, `status.<Op>`).
//!
//! Hints: `name_field`, `id_field`, `arn_template`, `arn_output`, `name_output` (empty to omit),
//! `id_template`/`id_output` (server-generated ids), `list_field`, `list_item_fields`,
//! `created_field`, `updated_field`, `deleted_field`, `redact`, `defaults` (JSON object),
//! `returns` (`ident` | `record` | `empty`), `wrap` (nest the view under a member; `Member[]`
//! nests it as a one-element list),
//! `read_map` (fold scalar fields into a map member), `time_format` (`epoch` | `epoch_ms` | `epoch_int` | `iso`),
//! `returns = "fields:A,B"` (only those members), `list_pluck` (list one member's values),
//! Attribute ops on a resource (sub-documents such as a bucket policy), per operation:
//! `field.<Op>` (stored member), `payload.<Op>` (store the raw request body), `unset.<Op>`,
//! `set_map.<Op>` (`AttributeName`/`AttributeValue` into a map member), `out.<Op>`,
//! `default.<Op>` (JSON output when unset), `missing.<Op>` (error code when unset),
//! `from.<Op>` (input member to store, when named differently), `merge.<Op>` (merge maps),
//! `value.<Op>` (store a JSON constant), `list_upsert.<Op>` (`Field:Key`), `list_remove.<Op>`
//! (`Field:Key:InputIds`; a stored map loses those keys), `returns = "const:{json}"`. Templates also get `{endpoint}`, `{uuid}`.
//! `not_found_code`, `exists_code`, `display`, `global` (account-wide, e.g. IAM),
//! `generate` (`Field=template,…` for server-generated members), `internal` (input members
//! stored as `_<Member>` and never returned). Members starting with `_` are never rendered.
//! ARN and id templates can use any string member of the stored body (`{Path}`).

use crate::{query, template, xml};
use mcle_sdk::crud::CrudResult;
use mcle_sdk::{
    CloudError, CrudRecord, CrudResource, CrudShaper, CrudTarget, CrudVerb, Host, OpInput,
    OpOutput, RequestContext, Scope,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;

pub struct AwsShaper {
    host: Host,
    protocol: &'static str,
}

impl AwsShaper {
    pub fn new(host: &Host, protocol: &'static str) -> Self {
        AwsShaper {
            host: host.clone(),
            protocol,
        }
    }

    fn rest(&self) -> bool {
        matches!(self.protocol, "restJson1" | "restXml")
    }

    /// The request's protocol: a service declaring several answers each client in its own.
    fn proto<'a>(&'a self, ctx: &'a RequestContext) -> &'a str {
        if ctx.protocol.is_empty() {
            self.protocol
        } else {
            &ctx.protocol
        }
    }
}

fn scope_parts(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

/// Hint `key` scoped to the current operation first, then resource-wide.
fn hint<'a>(res: &'a CrudResource, ctx: &RequestContext, key: &str) -> Option<&'a str> {
    res.hint(&format!("{key}.{}", ctx.op))
        .or_else(|| res.hint(key))
}

/// Where member `field` is kept in a stored body: `_<field>` when listed in `internal`.
fn stored(res: &CrudResource, ctx: &RequestContext, field: &str) -> String {
    if list_hint(res, ctx, "internal").contains(&field) {
        format!("_{field}")
    } else {
        field.to_string()
    }
}

fn list_hint<'a>(res: &'a CrudResource, ctx: &RequestContext, key: &str) -> Vec<&'a str> {
    hint(res, ctx, key)
        .map(|r| {
            r.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

const PROTOCOL_FIELDS: &[&str] = &["Action", "Version"];

impl AwsShaper {
    /// Request members: body plus, for REST protocols, path labels and query parameters.
    fn fields(&self, input: &OpInput) -> Map<String, Value> {
        let mut m = input.body.as_object().cloned().unwrap_or_default();
        if self.rest() {
            for (k, v) in input.query.iter().chain(input.path_params.iter()) {
                m.entry(k.clone())
                    .or_insert_with(|| Value::String(v.clone()));
            }
        }
        for f in PROTOCOL_FIELDS {
            m.remove(*f);
        }
        m
    }

    fn time(&self, res: &CrudResource, ctx: &RequestContext, t: time::OffsetDateTime) -> Value {
        let fmt = hint(res, ctx, "time_format").unwrap_or(match self.proto(ctx) {
            "awsJson1_0" | "awsJson1_1" | "rpcv2Cbor" => "epoch",
            _ => "iso",
        });
        if fmt == "epoch_ms" {
            json!(t.unix_timestamp_nanos() / 1_000_000)
        } else if fmt == "epoch_int" {
            Value::String(t.unix_timestamp().to_string())
        } else if fmt == "epoch" {
            json!(t.unix_timestamp_nanos() as f64 / 1e9)
        } else {
            Value::String(t.format(&Rfc3339).unwrap_or_default())
        }
    }

    fn arn_of(rec: &CrudRecord, res: &CrudResource) -> String {
        let f = res.hint("arn_output").unwrap_or("Arn");
        rec.body
            .get(f)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    fn view(&self, res: &CrudResource, ctx: &RequestContext, rec: &CrudRecord) -> Value {
        let mut out = rec.body.clone();
        if let Some(o) = out.as_object_mut() {
            o.retain(|k, _| !k.starts_with('_'));
            if let Some(f) = hint(res, ctx, "created_field") {
                o.insert(f.into(), self.time(res, ctx, rec.created));
            }
            if let Some(f) = hint(res, ctx, "updated_field") {
                o.insert(f.into(), self.time(res, ctx, rec.updated));
            }
        }
        out
    }

    fn ident(
        &self,
        res: &CrudResource,
        ctx: &RequestContext,
        rec: &CrudRecord,
    ) -> Map<String, Value> {
        let mut m = Map::new();
        let arn = res.hint("arn_output").unwrap_or("Arn");
        m.insert(arn.into(), Value::String(Self::arn_of(rec, res)));
        if let Some(f) = res.hint("id_output") {
            m.insert(
                f.into(),
                rec.body
                    .get(f)
                    .cloned()
                    .unwrap_or(Value::String(rec.name.clone())),
            );
        }
        match hint(res, ctx, "name_output") {
            Some("") => {}
            f => {
                m.insert(f.unwrap_or("Name").into(), Value::String(rec.name.clone()));
            }
        }
        m
    }

    /// Shapes one record for the response of `verb`.
    fn one(
        &self,
        res: &CrudResource,
        ctx: &RequestContext,
        verb: CrudVerb,
        rec: &CrudRecord,
    ) -> Value {
        let default = if verb == CrudVerb::Read {
            "record"
        } else {
            "ident"
        };
        let mut v = match hint(res, ctx, "returns").unwrap_or(default) {
            "record" => self.view(res, ctx, rec),
            "empty" => return json!({}),
            c if c.starts_with("const:") => {
                return serde_json::from_str(&c["const:".len()..]).unwrap_or_else(|_| json!({}))
            }
            f if f.starts_with("fields:") => {
                let view = self.view(res, ctx, rec);
                let keep: Vec<&str> = f["fields:".len()..].split(',').map(str::trim).collect();
                Value::Object(
                    view.as_object()
                        .map(|o| {
                            o.iter()
                                .filter(|(k, _)| keep.contains(&k.as_str()))
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect()
                        })
                        .unwrap_or_default(),
                )
            }
            _ => Value::Object(self.ident(res, ctx, rec)),
        };
        if let Some(map) = hint(res, ctx, "read_map").filter(|_| verb == CrudVerb::Read) {
            let mut folded = Map::new();
            if let Some(o) = v.as_object() {
                for (k, val) in o {
                    match (k == map, val) {
                        (true, Value::Object(inner)) => folded.extend(inner.clone()),
                        (false, Value::String(_) | Value::Number(_) | Value::Bool(_)) => {
                            folded.insert(
                                k.clone(),
                                Value::String(
                                    val.as_str()
                                        .map(str::to_string)
                                        .unwrap_or_else(|| val.to_string()),
                                ),
                            );
                        }
                        _ => {}
                    }
                }
            }
            v = json!({ map: folded });
        }
        match hint(res, ctx, "wrap").filter(|w| !w.is_empty()) {
            Some(w) if w.ends_with("[]") => json!({ w.trim_end_matches("[]"): [v] }),
            Some(w) => json!({ w: v }),
            None => v,
        }
    }

    /// Attribute writes (`field.<Op>` with `payload`/`unset`, or `set_map.<Op>`); `None` for
    /// ordinary updates.
    fn attribute_update(
        &self,
        res: &CrudResource,
        ctx: &RequestContext,
        existing: &CrudRecord,
        input: &OpInput,
    ) -> Option<Value> {
        let op = &ctx.op;
        let at = |k: &str| res.hint(&format!("{k}.{op}"));
        let mut body = existing.body.clone();
        let obj = body.as_object_mut()?;
        if let Some(map) = at("set_map") {
            let f = self.fields(input);
            let name = f.get("AttributeName").and_then(Value::as_str)?.to_string();
            let value = f.get("AttributeValue").cloned().unwrap_or(Value::Null);
            let entry = obj.entry(map).or_insert_with(|| json!({}));
            if let Some(m) = entry.as_object_mut() {
                m.insert(name, value);
            }
            return Some(body);
        }
        // `list_upsert.<Op>` = `Field:Key` (input member `Field`); `list_remove.<Op>` = `Field:Key:InputIds`.
        if let Some(spec) = at("list_upsert") {
            let (field, key) = spec.split_once(':')?;
            let incoming = self.fields(input).remove(field)?;
            let list = obj
                .entry(stored(res, ctx, field))
                .or_insert_with(|| json!([]));
            let items = list.as_array_mut()?;
            for new in incoming.as_array().into_iter().flatten() {
                match items.iter_mut().find(|i| i.get(key) == new.get(key)) {
                    Some(slot) => *slot = new.clone(),
                    None => items.push(new.clone()),
                }
            }
            return Some(body);
        }
        if let Some(spec) = at("list_remove") {
            let mut parts = spec.split(':');
            let (field, key, ids) = (parts.next()?, parts.next()?, parts.next()?);
            let remove: Vec<Value> = self.fields(input).remove(ids)?.as_array()?.clone();
            match obj.get_mut(&stored(res, ctx, field)) {
                Some(Value::Array(items)) => {
                    items.retain(|i| !i.get(key).is_some_and(|k| remove.contains(k)));
                }
                // Tags some services keep as a map; `Key` is empty for them.
                Some(Value::Object(map)) => {
                    map.retain(|k, _| !remove.iter().any(|r| r.as_str() == Some(k)));
                }
                _ => {}
            }
            return Some(body);
        }
        let field = at("field")?;
        if at("unset").is_some() {
            obj.remove(field);
        } else if at("payload").is_some() {
            obj.insert(
                field.into(),
                Value::String(String::from_utf8_lossy(&input.raw).into_owned()),
            );
        } else if let Some(v) = at("value") {
            obj.insert(field.into(), serde_json::from_str(v).unwrap_or(Value::Null));
        } else {
            let incoming = self
                .fields(input)
                .remove(at("from").unwrap_or(field))
                .unwrap_or(Value::Null);
            match (obj.get_mut(field), incoming) {
                (Some(Value::Object(dst)), Value::Object(src)) if at("merge").is_some() => {
                    dst.extend(src)
                }
                (_, v) => {
                    obj.insert(field.into(), v);
                }
            }
        }
        Some(body)
    }

    /// Attribute reads (`field.<Op>`): the stored member shaped by `out.<Op>` (`payload`,
    /// `spread`, or a member name; default wraps under the field name), or `default.<Op>` /
    /// `missing.<Op>` (error code, 404) when unset. `None` for ordinary reads.
    fn attribute_read(
        &self,
        res: &CrudResource,
        ctx: &RequestContext,
        rec: &CrudRecord,
    ) -> Result<Option<OpOutput>, CloudError> {
        let op = &ctx.op;
        let at = |k: &str| res.hint(&format!("{k}.{op}"));
        let Some(field) = at("field") else {
            return Ok(None);
        };
        let value = match rec
            .body
            .get(stored(res, ctx, field))
            .filter(|v| !v.is_null())
        {
            Some(v) => v.clone(),
            None => match (at("default"), at("missing")) {
                (Some(d), _) => {
                    let v: Value = serde_json::from_str(d).unwrap_or_else(|_| json!({}));
                    return Ok(Some(self.encode_with(res, ctx, v, true)));
                }
                (None, Some(code)) => {
                    return Err(CloudError::not_found(format!(
                        "The {field} does not exist for {}",
                        rec.name
                    ))
                    .with_code(code));
                }
                (None, None) => return Ok(Some(self.encode(res, ctx, json!({})))),
            },
        };
        Ok(Some(match at("out") {
            Some("payload") => OpOutput {
                status: 200,
                headers: vec![],
                body: mcle_sdk::io::Body::Text {
                    content_type: "application/json".into(),
                    data: value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string()),
                },
            },
            Some("spread") => self.encode_with(res, ctx, value, true),
            name => self.encode(res, ctx, json!({ name.unwrap_or(field): value })),
        }))
    }

    fn encode(&self, res: &CrudResource, ctx: &RequestContext, value: Value) -> OpOutput {
        self.encode_with(res, ctx, value, false)
    }

    /// `wire`: `value` is a document in wire form (parsed from XML, or a wire-form default).
    fn encode_with(
        &self,
        res: &CrudResource,
        ctx: &RequestContext,
        value: Value,
        wire: bool,
    ) -> OpOutput {
        let status = res
            .hint(&format!("status.{}", ctx.op))
            .and_then(|s| s.parse().ok())
            .unwrap_or(200u16);
        let lookup = |k: &str| res.hint(k);
        let ns = res.hint("xml.ns").unwrap_or("");
        let mut out = match self.proto(ctx) {
            "awsQuery" => {
                let style = xml::Style {
                    default_item: "member",
                    hint: &lookup,
                    rename: xml::same,
                    wire: false,
                };
                query::render_with(&ctx.op, ns, &ctx.request_id, &value, &style)
            }
            "ec2Query" => {
                let style = xml::Style {
                    default_item: "item",
                    hint: &lookup,
                    rename: xml::lower_first,
                    wire: false,
                };
                query::render_ec2(&ctx.op, ns, &ctx.request_id, &value, &style)
            }
            "restXml"
                if value.as_object().is_some_and(|o| o.is_empty())
                    && hint(res, ctx, "xml_root").is_none() =>
            {
                OpOutput {
                    status,
                    headers: vec![],
                    body: mcle_sdk::io::Body::Empty,
                }
            }
            "restXml" => {
                let style = xml::Style {
                    default_item: "member",
                    hint: &lookup,
                    rename: xml::same,
                    wire,
                };
                let root = hint(res, ctx, "xml_root").unwrap_or(&ctx.op);
                let body = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<{root} xmlns=\"{}\">{}</{root}>",
                    xml::escape(ns),
                    xml::members_of(&ctx.op, &value, &style)
                );
                query::xml_output(status, body)
            }
            _ if status == 204 => OpOutput {
                status,
                headers: vec![],
                body: mcle_sdk::io::Body::Empty,
            },
            "rpcv2Cbor" => crate::cbor::output(status, &value, &lookup),
            _ => OpOutput::json_status(status, value),
        };
        out.status = status;
        out
    }
}

impl CrudShaper for AwsShaper {
    fn target(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        verb: CrudVerb,
        input: &OpInput,
    ) -> Result<CrudTarget, CloudError> {
        let (account, region) = scope_parts(ctx);
        let parent = if res.hint("global").is_some() {
            account.clone()
        } else {
            format!("{account}/{region}")
        };
        if verb == CrudVerb::List {
            return Ok(CrudTarget {
                id: String::new(),
                name: String::new(),
                parent,
            });
        }
        if verb == CrudVerb::Create {
            if let Some(t) = res.hint("id_template") {
                let ids = self.host.ids.clone();
                let vars = BTreeMap::from([("uuid", ids.uuid().to_string())]);
                let name = template::expand(t, &vars, &|n| ids.alnum(n).to_ascii_lowercase());
                return Ok(CrudTarget {
                    id: format!("{parent}/{name}"),
                    name,
                    parent,
                });
            }
        }
        let field = if verb == CrudVerb::Create {
            hint(res, ctx, "name_field").unwrap_or("Name")
        } else {
            hint(res, ctx, "id_field")
                .or(hint(res, ctx, "name_field"))
                .unwrap_or("Name")
        };
        let fields = self.fields(input);
        // Query protocols send single-element lists for ids (`VpcId.1`).
        let raw = match fields.get(field) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(a)) if a.len() == 1 => a[0].as_str().unwrap_or_default().to_string(),
            _ => {
                return Err(CloudError::invalid(format!(
                    "1 validation error detected: Value null at '{field}' failed to satisfy constraint: Member must not be null"
                ))
                .with_code(if self.rest() || self.proto(ctx).starts_with("awsJson") || self.proto(ctx) == "rpcv2Cbor" { "ValidationException" } else { "ValidationError" }))
            }
        };
        let name = if raw.starts_with("arn:") {
            let t = res.hint("arn_template").unwrap_or("");
            template::matches(t, &raw)
                // An ARN of another region or account names another resource, not the
                // local one of the same name.
                .filter(|m| {
                    m.get("region").is_none_or(|r| *r == region)
                        && m.get("account").is_none_or(|a| *a == account)
                })
                .and_then(|m| m.get("name").cloned())
                .ok_or_else(|| {
                    self.not_found(
                        res,
                        &CrudTarget {
                            id: raw.clone(),
                            name: raw.clone(),
                            parent: parent.clone(),
                        },
                    )
                })?
        } else if let Some((_, rest)) = raw.split_once("://") {
            // URL identifiers: the last path segment (SQS queue URLs), or the URL without its
            // scheme with `url_id = "strip_scheme"` (IAM OIDC providers).
            match res.hint("url_id") {
                Some("strip_scheme") => rest.trim_end_matches('/').to_string(),
                _ => raw.rsplit('/').next().unwrap_or_default().to_string(),
            }
        } else if let Some(sep) = res.hint("id_trim") {
            // `family:revision` style ids name the resource before the separator.
            raw.split(sep).next().unwrap_or_default().to_string()
        } else {
            raw
        };
        Ok(CrudTarget {
            id: format!("{parent}/{name}"),
            name,
            parent,
        })
    }

    fn create_body(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        target: &CrudTarget,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (account, region) = scope_parts(ctx);
        let redact = list_hint(res, ctx, "redact");
        let internal = list_hint(res, ctx, "internal");
        let mut body: Map<String, Value> = res
            .hint("defaults")
            .and_then(|d| serde_json::from_str::<Map<String, Value>>(d).ok())
            .unwrap_or_default();
        for (k, v) in self.fields(input) {
            if internal.contains(&k.as_str()) {
                body.insert(format!("_{k}"), v);
            } else if !redact.contains(&k.as_str()) {
                // Default maps (e.g. SNS attributes) are merged with the caller's, not replaced.
                match (body.get_mut(&k), v) {
                    (Some(Value::Object(dst)), Value::Object(src)) => dst.extend(src),
                    (_, v) => {
                        body.insert(k, v);
                    }
                }
            }
        }
        // `copy.<Op>` = `Dst.Path=Src.Path,…`: file nested input under another member at create.
        let input_fields = self.fields(input);
        for spec in list_hint(res, ctx, "copy") {
            let Some((dst, src)) = spec.split_once('=') else {
                continue;
            };
            let root = Value::Object(input_fields.clone());
            let found = src
                .split('.')
                .try_fold(&root, |v, k| match k.parse::<usize>() {
                    Ok(i) => v.get(i),
                    Err(_) => v.get(k),
                })
                .cloned();
            if let Some(v) = found {
                let mut parts: Vec<&str> = dst.split('.').collect();
                let last = parts.pop().unwrap_or_default();
                let mut node = &mut body;
                for p in parts {
                    node = node
                        .entry(p.to_string())
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                        .ok_or_else(|| {
                            CloudError::internal(format!("copy target {dst} is not an object"))
                        })?;
                }
                node.insert(last.to_string(), v);
            }
        }
        let mut vars: BTreeMap<&str, String> = body
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.as_str(), s.to_string())))
            .collect();
        vars.insert("partition", "aws".to_string());
        vars.insert("region", region);
        vars.insert("account", account);
        vars.insert("name", target.name.clone());
        vars.insert("endpoint", ctx.public_base_url.clone());
        vars.insert("uuid", self.host.ids.uuid().to_string());
        let ids = self.host.ids.clone();
        let rand = |n| ids.pick_alphabet(n, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567");
        let arn = template::expand(
            res.hint("arn_template")
                .unwrap_or("arn:{partition}:unknown:{region}:{account}:{name}"),
            &vars,
            &|n| ids.alnum(n),
        );
        let mut generated = Vec::new();
        for spec in list_hint(res, ctx, "generate") {
            if let Some((field, t)) = spec.split_once('=') {
                generated.push((field.to_string(), template::expand(t, &vars, &rand)));
            }
        }
        for (k, v) in generated {
            body.insert(k, Value::String(v));
        }
        body.insert(
            res.hint("arn_output").unwrap_or("Arn").into(),
            Value::String(arn),
        );
        if let Some(f) = res.hint("id_output") {
            body.insert(f.into(), Value::String(target.name.clone()));
        }
        match res.hint("name_output") {
            Some("") => {}
            f => {
                body.insert(
                    f.unwrap_or("Name").into(),
                    Value::String(target.name.clone()),
                );
            }
        }
        Ok(Value::Object(body))
    }

    fn update_body(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        existing: &CrudRecord,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        if let Some(body) = self.attribute_update(res, ctx, existing, input) {
            return Ok(body);
        }
        let redact = list_hint(res, ctx, "redact");
        let id_field = hint(res, ctx, "id_field").unwrap_or("");
        let mut body = existing.body.clone();
        if let Some(dst) = body.as_object_mut() {
            for (k, v) in self.fields(input) {
                if !redact.contains(&k.as_str()) && k != id_field {
                    dst.insert(k, v);
                }
            }
        }
        Ok(body)
    }

    fn render(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        verb: CrudVerb,
        result: CrudResult<'_>,
    ) -> Result<OpOutput, CloudError> {
        if let (CrudVerb::Read, CrudResult::One { record, .. }) = (verb, &result) {
            if let Some(out) = self.attribute_read(res, ctx, record)? {
                return Ok(out);
            }
        }
        let value = match result {
            CrudResult::One { record, .. } => self.one(res, ctx, verb, record),
            CrudResult::Many(recs) => {
                if let Some(f) = hint(res, ctx, "list_pluck") {
                    let items: Vec<Value> =
                        recs.iter().filter_map(|r| r.body.get(f).cloned()).collect();
                    return Ok(self.encode(
                        res,
                        ctx,
                        json!({ hint(res, ctx, "list_field").unwrap_or("Items"): items }),
                    ));
                }
                let keep = list_hint(res, ctx, "list_item_fields");
                let items: Vec<Value> = recs
                    .iter()
                    .map(|r| {
                        let v = self.view(res, ctx, r);
                        if keep.is_empty() {
                            return v;
                        }
                        Value::Object(
                            v.as_object()
                                .map(|o| {
                                    o.iter()
                                        .filter(|(k, _)| keep.contains(&k.as_str()))
                                        .map(|(k, v)| (k.clone(), v.clone()))
                                        .collect()
                                })
                                .unwrap_or_default(),
                        )
                    })
                    .collect();
                let mut out = json!({ hint(res, ctx, "list_field").unwrap_or("Items"): items });
                // `list_extra`: fixed top-level members of the list output (S3 `Owner`).
                if let Some(Value::Object(extra)) =
                    hint(res, ctx, "list_extra").and_then(|e| serde_json::from_str(e).ok())
                {
                    for (k, v) in extra {
                        out[k] = v;
                    }
                }
                out
            }
            CrudResult::Deleted(rec) => {
                if hint(res, ctx, "returns") == Some("empty") {
                    json!({})
                } else {
                    let mut m = self.ident(res, ctx, rec);
                    if let Some(f) = hint(res, ctx, "deleted_field") {
                        m.insert(f.into(), self.time(res, ctx, self.host.clock.now()));
                    }
                    Value::Object(m)
                }
            }
        };
        Ok(self.encode(res, ctx, value))
    }

    fn not_found(&self, res: &CrudResource, target: &CrudTarget) -> CloudError {
        CloudError::not_found(format!(
            "{} can't find the specified {}: {}",
            res.hint("display").unwrap_or("MCLE"),
            res.type_name,
            target.name
        ))
        .with_code(
            res.hint("not_found_code")
                .unwrap_or("ResourceNotFoundException"),
        )
    }

    fn already_exists(&self, res: &CrudResource, target: &CrudTarget) -> CloudError {
        CloudError::already_exists(format!(
            "The operation failed because the {} {} already exists.",
            res.type_name, target.name
        ))
        .with_code(res.hint("exists_code").unwrap_or("ResourceExistsException"))
    }
}

/// Filters `recs` for list operation `op` by `list_match.<Op>` = `InputKey=BodyField;…`: a
/// record matches when, for every input key the request sets, one of its values equals the
/// body field (or an element of it, for list fields). When the request names values that match
/// nothing and `list_missing.<Op>` is set, that error code is returned.
pub fn filter_list(
    res: &CrudResource,
    op: &str,
    input: &Map<String, Value>,
    recs: Vec<CrudRecord>,
) -> Result<Vec<CrudRecord>, CloudError> {
    let Some(spec) = res.hint(&format!("list_match.{op}")) else {
        return Ok(recs);
    };
    let wanted = |v: &Value| -> Vec<Value> {
        match v {
            Value::Array(a) => a.clone(),
            Value::Null => vec![],
            other => vec![other.clone()],
        }
    };
    let mut out = recs;
    for pair in spec.split(';') {
        let Some((key, field)) = pair.split_once('=') else {
            continue;
        };
        let values = wanted(input.get(key).unwrap_or(&Value::Null));
        if values.is_empty() {
            continue;
        }
        out.retain(|r| match r.body.get(field) {
            Some(Value::Array(a)) => a.iter().any(|x| values.contains(x)),
            Some(v) => values.contains(v),
            None => false,
        });
        if out.is_empty() {
            if let Some(code) = res.hint(&format!("list_missing.{op}")) {
                return Err(CloudError::not_found(format!(
                    "One or more {} not found",
                    res.type_name.replace('_', " ")
                ))
                .with_code(code));
            }
        }
    }
    Ok(out)
}
