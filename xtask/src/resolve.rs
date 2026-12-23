use crate::ir::{IrService, Matcher, Verb};
use crate::manifest::{root, ServiceEntry};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct ResolvedOp {
    pub name: String,
    pub matcher: Matcher,
    pub alt_matchers: Vec<Matcher>,
    pub iam_action: String,
    pub resource: String,
    pub level: String,
    pub plane: String,
    pub lro: String,
    pub emits: Vec<String>,
    pub idempotency: String,
    pub crud: Option<(String, Verb)>,
    pub custom: bool,
    pub permissions: Vec<ResolvedPermission>,
}

#[derive(Debug, Clone)]
pub struct ResolvedPermission {
    pub action: String,
    /// `None`: omitted on an operation whose resource is no template.
    pub resource: Option<String>,
    pub check: String,
    pub context: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub protocol: String,
    pub signing_name: String,
    pub ops: Vec<ResolvedOp>,
    pub catalog: Option<Catalog>,
    pub unknown_overrides: Vec<String>,
    /// Per CRUD resource type, hints derived from the spec (manual hints override them).
    pub auto_hints: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub actions: Vec<String>,
    pub operations: BTreeMap<String, String>,
}

pub fn load_spec(entry: &ServiceEntry) -> Result<IrService> {
    let api = &entry.toml.service.api;
    let mut merged: Option<IrService> = None;
    for rel in std::iter::once(&api.spec).chain(api.extra_specs.iter()) {
        let path = root().join(rel);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading spec {}", path.display()))?;
        let doc: Value = serde_json::from_str(&text)
            .with_context(|| format!("parsing spec {}", path.display()))?;
        let svc = crate::spec::load(&api.format, &doc, entry.toml.service.protocol.as_deref())?;
        match merged.as_mut() {
            None => merged = Some(svc),
            Some(m) => {
                for op in svc.ops {
                    match m.ops.iter_mut().find(|o| o.name == op.name) {
                        // An older version's route keeps serving clients built against it.
                        Some(o) => {
                            for alt in std::iter::once(op.matcher).chain(op.alt_matchers) {
                                if o.matcher != alt && !o.alt_matchers.contains(&alt) {
                                    o.alt_matchers.push(alt);
                                }
                            }
                        }
                        None => m.ops.push(op),
                    }
                }
            }
        }
    }
    let mut svc = merged.context("no spec files")?;
    for (name, x) in &entry.toml.extra_ops {
        if svc.ops.iter().any(|o| &o.name == name) {
            bail!(
                "{}: extra_ops.{name} duplicates a spec operation",
                entry.dir.display()
            );
        }
        svc.ops.push(crate::ir::IrOp {
            name: name.clone(),
            alt_matchers: vec![],
            matcher: Matcher::Rest {
                method: x.method.to_ascii_uppercase(),
                path: x.path.clone(),
                query: vec![],
            },
            iam_action: x.iam_action.clone(),
            crud_guess: crate::ir::guess_crud(name),
            lro: "none".into(),
            last_path_param: crate::ir::last_path_param(&x.path),
            idempotency: "none".into(),
        });
    }
    svc.ops.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(svc)
}

fn load_catalog(entry: &ServiceEntry) -> Result<Option<Catalog>> {
    let Some(p) = &entry.toml.service.api.iam_catalog else {
        return Ok(None);
    };
    let path = root().join(p);
    let doc: Value = serde_json::from_str(
        &std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?,
    )?;
    let actions = doc
        .get("actions")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let operations = doc
        .get("operations")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(Catalog {
        actions,
        operations,
    }))
}

/// A permission without its own resource is checked on the operation's.
fn permissions(ov: &crate::manifest::OpOverride) -> Vec<ResolvedPermission> {
    let own = ov
        .resource
        .as_deref()
        .and_then(|r| match r.split_once(':') {
            None if r == "scope" => Some(String::new()),
            Some(("template", t)) => Some(t.to_string()),
            Some(("path" | "body" | "query", name)) => Some(format!("{{{name}}}")),
            _ => None,
        });
    ov.permissions
        .iter()
        .map(|p| ResolvedPermission {
            action: p.action.clone(),
            resource: p.resource.clone().or_else(|| own.clone()),
            check: p.check.clone().unwrap_or_else(|| "always".into()),
            context: p.context.clone(),
        })
        .collect()
}

fn resource_expr(spec: &str) -> Result<String> {
    let lit = |s: &str| format!("{s:?}");
    Ok(match spec.split_once(':') {
        None if spec == "scope" => "ResourceExtractor::Scope".into(),
        Some(("path", p)) => format!("ResourceExtractor::PathParam({})", lit(p)),
        Some(("body", p)) => format!("ResourceExtractor::BodyField({})", lit(p)),
        Some(("query", p)) => format!("ResourceExtractor::QueryParam({})", lit(p)),
        Some(("template", t)) => format!("ResourceExtractor::Template({})", lit(t)),
        _ => bail!("bad resource extractor `{spec}` (scope|path:x|body:x|query:x|template:...)"),
    })
}

pub fn resolve(entry: &ServiceEntry) -> Result<Resolved> {
    let ir = load_spec(entry)?;
    let t = &entry.toml;
    let catalog = load_catalog(entry)?;
    let default_level = t.defaults.level.clone().unwrap_or_else(|| "L1".into());
    let default_plane = t.defaults.plane.clone().unwrap_or_else(|| "control".into());
    let mut ops = Vec::new();
    for o in &ir.ops {
        let ov = t.ops.get(&o.name).cloned().unwrap_or_default();
        let crud = match ov.crud.as_deref() {
            Some("none") => None,
            Some(s) => {
                let (ty, v) = s
                    .split_once(':')
                    .with_context(|| format!("{}: crud must be `type:verb`", o.name))?;
                Some((
                    ty.to_string(),
                    Verb::parse(v).with_context(|| format!("{}: bad verb `{v}`", o.name))?,
                ))
            }
            // A custom op is served by the facade; never bind it by name guess.
            None if ov.custom => None,
            None => o
                .crud_guess
                .clone()
                .filter(|(ty, _)| t.crud.resources.contains_key(ty)),
        };
        if let Some((ty, _)) = &crud {
            if !t.crud.resources.contains_key(ty) {
                bail!(
                    "{}: op {} binds undeclared CRUD resource `{ty}`",
                    entry.dir.display(),
                    o.name
                );
            }
        }
        let level = ov.level.clone().unwrap_or_else(|| {
            if crud.is_some() || ov.custom {
                default_level.clone()
            } else {
                "L0".into()
            }
        });
        // A name-guessed binding on an op that stays at L0 would claim CRUD it doesn't serve.
        let crud = if ov.crud.is_none() && level == "L0" {
            None
        } else {
            crud
        };
        let iam_action = ov
            .iam_action
            .clone()
            .or_else(|| {
                catalog
                    .as_ref()
                    .and_then(|c| c.operations.get(&o.name).cloned())
            })
            .unwrap_or_else(|| o.iam_action.clone());
        let resource = match &ov.resource {
            Some(r) => resource_expr(r)?,
            None => {
                let hints = crud.as_ref().and_then(|(ty, _)| t.crud.resources.get(ty));
                let body_field = hints.and_then(|h| match crud.as_ref().map(|c| &c.1) {
                    Some(Verb::Create) => h.get("name_field"),
                    Some(Verb::List) => None,
                    _ => h.get("id_field").or(h.get("name_field")),
                });
                match (&o.matcher, body_field, &o.last_path_param) {
                    (Matcher::Target(_) | Matcher::QueryAction(_), Some(f), _) => {
                        format!("ResourceExtractor::BodyField({f:?})")
                    }
                    (_, _, Some(p))
                        if !matches!(
                            crud.as_ref().map(|c| &c.1),
                            Some(Verb::List) | Some(Verb::Create)
                        ) =>
                    {
                        format!("ResourceExtractor::PathParam({p:?})")
                    }
                    _ => "ResourceExtractor::Scope".into(),
                }
            }
        };
        let matcher = match (&o.matcher, &ov.path) {
            (Matcher::Rest { method, query, .. }, Some(p)) => {
                let (path, keys) = p.split_once('?').unwrap_or((p, ""));
                let keys = keys.split('&').filter(|k| !k.is_empty());
                Matcher::Rest {
                    method: method.clone(),
                    path: path.into(),
                    query: query
                        .iter()
                        .cloned()
                        .chain(keys.map(str::to_string))
                        .collect(),
                }
            }
            (_, Some(_)) => bail!("{}: path override on non-REST op", o.name),
            (m, None) => m.clone(),
        };
        // Google Cloud judges IAM on full resource names, which the REST path spells out.
        let resource = match &matcher {
            Matcher::Rest { method, path, .. }
                if ov.resource.is_none() && t.service.cloud == "gcp" =>
            {
                crate::gcp::resource(&o.name, method, path)
            }
            Matcher::Rest { path, .. } if ov.resource.is_none() && t.service.cloud == "ibm" => {
                crate::ibm::resource(path).unwrap_or(resource)
            }
            Matcher::Rest { path, .. } if ov.resource.is_none() && t.service.cloud == "azure" => {
                crate::azure::resource(&t.service.name, path).unwrap_or(resource)
            }
            Matcher::Rest { path, .. } if ov.resource.is_none() && t.service.cloud == "oci" => {
                crate::oci::resource(path).unwrap_or(resource)
            }
            _ => resource,
        };
        ops.push(ResolvedOp {
            name: o.name.clone(),
            matcher,
            alt_matchers: o.alt_matchers.clone(),
            iam_action,
            resource,
            level,
            plane: ov.plane.clone().unwrap_or_else(|| default_plane.clone()),
            lro: ov.lro.clone().unwrap_or_else(|| o.lro.clone()),
            emits: ov.emits.clone(),
            idempotency: o.idempotency.clone(),
            crud,
            custom: ov.custom,
            permissions: permissions(&ov),
        });
    }
    let unknown_overrides = t
        .ops
        .keys()
        .filter(|k| !ir.ops.iter().any(|o| &o.name == *k))
        .cloned()
        .collect();
    let auto_hints = auto_hints(entry, &ir.protocol, &ops)?;
    Ok(Resolved {
        auto_hints,
        protocol: ir.protocol,
        signing_name: t.service.signing_name.clone().unwrap_or(ir.signing_name),
        ops,
        catalog,
        unknown_overrides,
    })
}

fn auto_hints(
    entry: &ServiceEntry,
    protocol: &str,
    ops: &[ResolvedOp],
) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let api = &entry.toml.service.api;
    let mut out = BTreeMap::new();
    if api.format != "smithy" {
        return Ok(out);
    }
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(root().join(&api.spec))?)?;
    for ty in entry.toml.crud.resources.keys() {
        let bound: Vec<&ResolvedOp> = ops
            .iter()
            .filter(|o| o.crud.as_ref().is_some_and(|(t, _)| t == ty))
            .collect();
        let mut names: Vec<String> = bound.iter().map(|o| o.name.clone()).collect();
        // `xml_ops`: custom ops whose output shapes also feed this resource's XML hints.
        if let Some(extra) = entry.toml.crud.resources[ty].get("xml_ops") {
            names.extend(extra.split(',').map(|s| s.trim().to_string()));
        }
        // Hints for every protocol a client may use: `xml.*` and `cbor.*` keys do not overlap.
        let declared = crate::spec::smithy::protocols(&doc);
        let speaks = |p: &str| protocol == p || declared.iter().any(|d| d == p);
        let mut h = BTreeMap::new();
        if speaks("awsQuery") || speaks("ec2Query") || speaks("restXml") {
            h.extend(crate::spec::smithy::xml_hints(&doc, &names));
        }
        if speaks("rpcv2Cbor") {
            h.extend(crate::spec::smithy::cbor_hints(&doc, &names));
        }
        // Non-200 success codes from the http trait, per operation.
        for o in &bound {
            if let Some(code) = crate::spec::smithy::http_code(&doc, &o.name).filter(|c| *c != 200)
            {
                h.insert(format!("status.{}", o.name), code.to_string());
            }
        }
        out.insert(ty.clone(), h);
    }
    Ok(out)
}
