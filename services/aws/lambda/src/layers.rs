//! Lambda layers: published versions, and the files they add to a function's package.
//!
//! Functions run from one directory, so a layer's files are laid out below it rather than in
//! `/opt`, and the function's own files win.

use crate::{invalid, not_found, now_iso, scope, Lambda};
use bytes::Bytes;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, Store};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path};

const NS: &str = "lambda-layers";
const COUNTERS: &str = "lambda-layer-counters";
const MAX_LAYERS: usize = 5;

/// `account/region/name`, from a layer name or ARN.
fn layer_key(ctx: &RequestContext, name: &str) -> Result<String, CloudError> {
    let (account, region) = scope(ctx);
    let name = match name.strip_prefix("arn:") {
        Some(_) => {
            let p: Vec<&str> = name.split(':').collect();
            if p.get(3) != Some(&region.as_str()) || p.get(4) != Some(&account.as_str()) {
                return Err(invalid(
                    "MCLE supports layers of the caller's own account and region",
                ));
            }
            p.get(6).copied().unwrap_or_default()
        }
        None => name,
    };
    let valid = !name.is_empty()
        && name.len() <= 140
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid {
        return Err(invalid(format!("Invalid layer name: {name}")));
    }
    Ok(format!("{account}/{region}/{name}"))
}

/// The layer ARN and version of a layer version ARN.
fn split_arn(arn: &str) -> Result<(&str, u64), CloudError> {
    arn.rsplit_once(':')
        .filter(|(layer, _)| layer.split(':').count() == 7 && layer.contains(":layer:"))
        .and_then(|(layer, v)| Some((layer, v.parse().ok()?)))
        .ok_or_else(|| invalid(format!("Invalid layer version ARN: {arn}")))
}

impl Lambda {
    fn layer_store(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), NS)
    }

    fn layer_version(
        &self,
        ctx: &RequestContext,
        name: &str,
        version: u64,
    ) -> Result<Value, CloudError> {
        let key = format!("{}/{version:010}", layer_key(ctx, name)?);
        self.layer_store()
            .get(&ctx.sandbox, &key)
            .ok_or_else(|| not_found("The resource you requested does not exist.".into()))
    }

    fn layer_content(&self, ctx: &RequestContext, record: &Value) -> Value {
        let mut out = record.clone();
        let key = record["_code"].as_str().unwrap_or_default();
        out["Content"]["Location"] = json!(format!("{}/lambda-code/{key}", ctx.public_base_url));
        if let Some(o) = out.as_object_mut() {
            o.retain(|k, _| !k.starts_with('_'));
        }
        out
    }

    fn layer_versions(
        &self,
        ctx: &RequestContext,
        prefix: &str,
        b: &OpInput,
    ) -> Vec<(String, Value)> {
        let runtime = b.lookup("CompatibleRuntime");
        let architecture = b.lookup("CompatibleArchitecture");
        let has = |v: &Value, k: &str, wanted: &Option<String>| {
            wanted.as_ref().is_none_or(|w| {
                v[k].as_array()
                    .is_some_and(|a| a.iter().any(|x| x == w.as_str()))
            })
        };
        let mut all = self.layer_store().list(&ctx.sandbox, prefix);
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all.retain(|(_, v)| {
            has(v, "CompatibleRuntimes", &runtime)
                && has(v, "CompatibleArchitectures", &architecture)
        });
        all
    }

    pub(crate) fn layer_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let name = input.lookup("LayerName").unwrap_or_default();
        let version = input
            .lookup("VersionNumber")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        Ok(match op {
            "PublishLayerVersion" => {
                let key = layer_key(ctx, &name)?;
                let mut code = Map::new();
                self.apply_code(ctx, &b["Content"], &mut code)?;
                if !code.contains_key("_code") {
                    return Err(invalid("Content needs ZipFile or S3Bucket and S3Key"));
                }
                let counters: Store<u64> = Store::new(self.host.state.clone(), COUNTERS);
                let number = counters.get(&ctx.sandbox, &key).unwrap_or(0) + 1;
                counters
                    .put(&ctx.sandbox, &key, &number)
                    .map_err(|e| CloudError::internal(e.to_string()))?;
                let (account, region) = scope(ctx);
                let layer = key.rsplit('/').next().unwrap_or_default();
                let arn = format!("arn:aws:lambda:{region}:{account}:layer:{layer}");
                let mut record = json!({
                    "LayerArn": arn, "LayerVersionArn": format!("{arn}:{number}"),
                    "Version": number, "CreatedDate": now_iso(&self.host),
                    "Content": {"CodeSha256": code["CodeSha256"], "CodeSize": code["CodeSize"]},
                    "_code": code["_code"],
                });
                for k in [
                    "Description",
                    "LicenseInfo",
                    "CompatibleRuntimes",
                    "CompatibleArchitectures",
                ] {
                    if let Some(v) = b.get(k) {
                        record[k] = v.clone();
                    }
                }
                self.layer_store()
                    .put(&ctx.sandbox, &format!("{key}/{number:010}"), &record)
                    .map_err(|e| CloudError::internal(e.to_string()))?;
                OpOutput::json_status(201, self.layer_content(ctx, &record))
            }
            "GetLayerVersion" => {
                let record = self.layer_version(ctx, &name, version)?;
                OpOutput::json(self.layer_content(ctx, &record))
            }
            "GetLayerVersionByArn" => {
                let arn = input.lookup("Arn").unwrap_or_default();
                let (layer, version) = split_arn(&arn)?;
                let record = self.layer_version(ctx, layer, version)?;
                OpOutput::json(self.layer_content(ctx, &record))
            }
            "AddLayerVersionPermission"
            | "RemoveLayerVersionPermission"
            | "GetLayerVersionPolicy" => {
                let mut record = self.layer_version(ctx, &name, version)?;
                let mut statements = record["_policy"].as_array().cloned().unwrap_or_default();
                let revision = record["_revision"].as_str().map(str::to_string);
                let given = input
                    .body_str("RevisionId")
                    .or_else(|| input.query("RevisionId"));
                if op != "GetLayerVersionPolicy"
                    && given.is_some_and(|r| revision.as_deref() != Some(r))
                {
                    return Err(CloudError::new(
                        mcle_sdk::error::ErrorKind::Conflict,
                        "The Revision Id provided does not match the latest Revision Id.",
                    )
                    .with_code("PreconditionFailedException")
                    .with_status(412));
                }
                let none = || not_found("No policy is associated with the given resource.".into());
                if op == "GetLayerVersionPolicy" {
                    if statements.is_empty() {
                        return Err(none());
                    }
                    let doc =
                        json!({"Version": "2012-10-17", "Id": "default", "Statement": statements});
                    return Ok(OpOutput::json(
                        json!({"Policy": doc.to_string(), "RevisionId": revision}),
                    ));
                }
                let next = self.host.ids.uuid().to_string();
                let out = if op == "AddLayerVersionPermission" {
                    let sid = input.body_str("StatementId").unwrap_or_default();
                    let principal = input.body_str("Principal").unwrap_or_default();
                    let organization = input.body_str("OrganizationId");
                    if input.body_str("Action") != Some("lambda:GetLayerVersion") {
                        return Err(invalid("Action must be lambda:GetLayerVersion"));
                    }
                    let account =
                        principal.len() == 12 && principal.bytes().all(|b| b.is_ascii_digit());
                    if sid.is_empty() || !(account || principal == "*") {
                        return Err(invalid(
                            "A StatementId and a Principal of an account ID or * are required",
                        ));
                    }
                    if organization.is_some() && principal != "*" {
                        return Err(invalid("With OrganizationId, Principal must be *"));
                    }
                    if statements.iter().any(|s| s["Sid"] == sid) {
                        return Err(crate::conflict(format!(
                            "The statement id ({sid}) provided already exists."
                        )));
                    }
                    let mut statement = json!({
                        "Sid": sid,
                        "Effect": "Allow",
                        "Principal": if account { json!({"AWS": format!("arn:aws:iam::{principal}:root")}) } else { json!("*") },
                        "Action": "lambda:GetLayerVersion",
                        "Resource": record["LayerVersionArn"],
                    });
                    if let Some(o) = organization {
                        statement["Condition"] = json!({"StringEquals": {"aws:PrincipalOrgID": o}});
                    }
                    statements.push(statement.clone());
                    OpOutput::json_status(
                        201,
                        json!({"Statement": statement.to_string(), "RevisionId": next}),
                    )
                } else {
                    let sid = input.param("StatementId").unwrap_or_default();
                    let before = statements.len();
                    statements.retain(|s| s["Sid"] != sid);
                    if statements.len() == before {
                        return Err(not_found(format!(
                            "Statement {sid} is not found in resource policy."
                        )));
                    }
                    OpOutput::empty(204)
                };
                record["_policy"] = json!(statements);
                record["_revision"] = json!(next);
                let key = format!("{}/{version:010}", layer_key(ctx, &name)?);
                self.layer_store()
                    .put(&ctx.sandbox, &key, &record)
                    .map_err(|e| CloudError::internal(e.to_string()))?;
                out
            }
            "DeleteLayerVersion" => {
                let key = format!("{}/{version:010}", layer_key(ctx, &name)?);
                self.layer_store().delete(&ctx.sandbox, &key);
                OpOutput::empty(204)
            }
            "ListLayerVersions" => {
                let prefix = format!("{}/", layer_key(ctx, &name)?);
                let mut found: Vec<Value> = self
                    .layer_versions(ctx, &prefix, input)
                    .into_iter()
                    .map(|(_, mut v)| {
                        if let Some(o) = v.as_object_mut() {
                            o.retain(|k, _| {
                                !k.starts_with('_') && k != "Content" && k != "LayerArn"
                            });
                        }
                        v
                    })
                    .collect();
                found.reverse();
                OpOutput::json(json!({ "LayerVersions": found }))
            }
            "ListLayers" => {
                let (account, region) = scope(ctx);
                let prefix = format!("{account}/{region}/");
                let mut latest = BTreeMap::new();
                for (key, mut v) in self.layer_versions(ctx, &prefix, input) {
                    let layer = key.rsplit('/').nth(1).unwrap_or_default().to_string();
                    let arn = v["LayerArn"].clone();
                    if let Some(o) = v.as_object_mut() {
                        o.retain(|k, _| !k.starts_with('_') && k != "Content" && k != "LayerArn");
                    }
                    latest.insert(
                        layer.clone(),
                        json!({"LayerName": layer, "LayerArn": arn, "LatestMatchingVersion": v}),
                    );
                }
                OpOutput::json(json!({"Layers": latest.into_values().collect::<Vec<_>>()}))
            }
            _ => return Err(CloudError::not_implemented("lambda", op)),
        })
    }

    /// Turns the layer ARNs of a function's configuration into what is kept: each layer's ARN
    /// and size, and its code so that deleting the version leaves the function working.
    pub(crate) fn apply_layers(
        &self,
        ctx: &RequestContext,
        body: &mut Value,
        runtime: &str,
    ) -> Result<(), CloudError> {
        let Some(sent) = body.get("Layers").filter(|v| !v.is_null()) else {
            return Ok(());
        };
        let arns: Vec<String> = sent
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        if arns.len() > MAX_LAYERS {
            return Err(invalid("Cannot reference more than 5 layers."));
        }
        if !arns.is_empty() && !(runtime.starts_with("python") || runtime.starts_with("nodejs")) {
            return Err(invalid(
                "MCLE supports layers on the python and nodejs runtimes",
            ));
        }
        let (mut layers, mut code) = (Vec::new(), Vec::new());
        let mut seen = Vec::new();
        for arn in &arns {
            let (layer, version) = split_arn(arn)?;
            if seen.contains(&layer) {
                return Err(invalid(
                    "Two different versions of the same layer are not allowed to be referenced in the same function.",
                ));
            }
            seen.push(layer);
            let record = self
                .layer_version(ctx, layer, version)
                .map_err(|_| invalid(format!("Layer version {arn} does not exist.")))?;
            layers.push(json!({"Arn": arn, "CodeSize": record["Content"]["CodeSize"]}));
            code.push(record["_code"].clone());
        }
        body["Layers"] = Value::Array(layers);
        body["_LayerCode"] = Value::Array(code);
        Ok(())
    }

    /// The files of a configuration's layers, later layers over earlier ones, and the search
    /// paths they need.
    pub(crate) fn layer_files(
        &self,
        ctx: &RequestContext,
        cfg: &Value,
        env: &mut BTreeMap<String, String>,
    ) -> Vec<(String, Bytes)> {
        let mut files = BTreeMap::new();
        let codes = cfg["_LayerCode"].as_array().cloned().unwrap_or_default();
        for key in codes.iter().filter_map(Value::as_str) {
            let zip = self.load_code(ctx, key);
            // Checked when it was published, so it unpacks.
            let _ = mcle_runtime::zip::for_each(
                &zip,
                mcle_runtime::zip::MAX_UNPACKED,
                |name| {
                    !name.ends_with('/')
                        && Path::new(name)
                            .components()
                            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
                },
                |e| {
                    files.insert(e.name, Bytes::from(e.data));
                },
            );
        }
        if files.is_empty() {
            return Vec::new();
        }
        let runtime = cfg["Runtime"].as_str().unwrap_or_default();
        let (variable, paths) = if let Some(v) = runtime.strip_prefix("nodejs") {
            let major = v.split('.').next().unwrap_or_default();
            (
                "NODE_PATH",
                format!("nodejs/node_modules:nodejs/node{major}/node_modules"),
            )
        } else {
            (
                "PYTHONPATH",
                format!("python:python/lib/{runtime}/site-packages"),
            )
        };
        let joined = match env.get(variable) {
            Some(own) => format!("{own}:{paths}"),
            None => paths,
        };
        env.insert(variable.into(), joined);
        files.into_iter().collect()
    }
}
