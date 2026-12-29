#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine;
use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_secrets::{
    NewVersion, Secret, SecretsEngine, SecretsError, Selector, Version, VersionState,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Secret metadata is generic CRUD; versions are the secrets engine's, keyed by the secret's
/// resource name.
pub struct SecretManager {
    generic: GenericCrudFacade,
    versions: SecretsEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(SecretManager {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        versions: SecretsEngine::new(host),
        host: host.clone(),
    })
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for SecretManager {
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
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = ["secret", "location_secret"]
                .iter()
                .any(|ty| self.generic.engine().get(&ctx.sandbox, ty, &name).is_some());
            if !exists {
                return Err(CloudError::new(
                    ErrorKind::NotFound,
                    format!("Secret [{name}] not found."),
                )
                .with_code("NOT_FOUND"));
            }
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        if meta.name.contains("secrets.versions.") || meta.name.ends_with(".addVersion") {
            return self.version_op(ctx, meta.name, &input);
        }
        let deleting = meta.name.ends_with("secrets.delete");
        let mut input = input;
        match meta.name.rsplit('.').next().unwrap_or_default() {
            "create" => {
                if input.param("locationsId").is_some() && !input.body["replication"].is_null() {
                    return Err(invalid(
                        "A regional secret has no replication policy.".into(),
                    ));
                }
                self.secret_options(&mut input)?;
            }
            "patch" => {
                if input.query("updateMask").is_none_or(str::is_empty) {
                    return Err(invalid("updateMask is required.".into()));
                }
                self.expire(&ctx.sandbox, &secret_name(&input));
                self.secret_options(&mut input)?;
            }
            "list" => {
                if input.query("filter").is_some_and(|f| !f.is_empty()) {
                    return Err(invalid("MCLE does not support filtering secrets.".into()));
                }
                let p = |k| input.param(k).unwrap_or_default();
                let (ty, parent) = match input.param("locationsId") {
                    Some(l) => (
                        "location_secret",
                        format!("projects/{}/locations/{l}", p("projectsId")),
                    ),
                    None => ("secret", format!("projects/{}", p("projectsId"))),
                };
                for r in self.generic.engine().list(&ctx.sandbox, ty, &parent) {
                    self.expire(&ctx.sandbox, &r.id);
                }
            }
            _ => self.expire(&ctx.sandbox, &secret_name(&input)),
        }
        let out = self.generic.serve_now(ctx, meta, input.clone())?;
        if deleting && out.status < 300 {
            let secret = secret_name(&input);
            self.migrate(&ctx.sandbox, &secret);
            self.versions.purge(&ctx.sandbox, &secret);
        }
        Ok(out)
    }
}

fn secret_name(input: &OpInput) -> String {
    let p = |k| input.param(k).unwrap_or_default();
    match input.param("locationsId") {
        Some(l) => format!(
            "projects/{}/locations/{l}/secrets/{}",
            p("projectsId"),
            p("secretsId")
        ),
        None => format!("projects/{}/secrets/{}", p("projectsId"), p("secretsId")),
    }
}

fn err(kind: ErrorKind, code: &str, msg: String) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

fn invalid(msg: String) -> CloudError {
    err(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", msg)
}

fn not_found(what: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "NOT_FOUND",
        format!("{what} not found or has been destroyed."),
    )
}

fn precondition(msg: String) -> CloudError {
    err(ErrorKind::InvalidArgument, "FAILED_PRECONDITION", msg)
}

fn engine_error(e: SecretsError, version: &str) -> CloudError {
    match e {
        SecretsError::Destroyed => {
            precondition(format!("Secret Version [{version}] is in DESTROYED state."))
        }
        SecretsError::NoSuchVersion => not_found(&format!("Secret Version [{version}]")),
        other => CloudError::internal(format!("{other:?}")),
    }
}

/// CRC32C (Castagnoli), as `dataCrc32c` carries it.
fn crc32c(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for b in data {
        crc ^= u32::from(*b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn state_name(s: VersionState) -> &'static str {
    match s {
        VersionState::Enabled => "ENABLED",
        VersionState::Disabled => "DISABLED",
        VersionState::Destroyed => "DESTROYED",
    }
}

/// `"86400s"` (a protobuf Duration in JSON) as seconds.
fn seconds(v: &Value) -> Option<i64> {
    let s = v.as_str()?.strip_suffix('s')?;
    s.parse::<f64>().ok().map(|f| f as i64)
}

/// Snapshots from before the secrets engine stored each version as a CRUD record.
const OLD_VERSION: &str = "secret_version";

fn old_time(v: &Value) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(v.as_str()?, &time::format_description::well_known::Rfc3339).ok()
}

impl SecretManager {
    /// Moves a secret's old version records into the engine.
    fn migrate(&self, sb: &mcle_sdk::SandboxId, secret: &str) {
        let crud = self.generic.engine();
        let old: Vec<_> = crud
            .list(sb, OLD_VERSION, secret)
            .into_iter()
            .filter(|r| r.parent == secret)
            .collect();
        if old.is_empty() {
            return;
        }
        let versions = old
            .iter()
            .map(|r| {
                let b = &r.body;
                let state = match b["state"].as_str() {
                    Some("DISABLED") => VersionState::Disabled,
                    Some("DESTROYED") => VersionState::Destroyed,
                    _ => VersionState::Enabled,
                };
                let payload = b["payload"]["data"].as_str().map(|d| {
                    let crc = base64::engine::general_purpose::STANDARD
                        .decode(d)
                        .map(|x| crc32c(&x))
                        .unwrap_or_default();
                    json!({"data": d, "dataCrc32c": crc.to_string()})
                });
                Version {
                    id: r.name.clone(),
                    seq: r.name.parse().unwrap_or(0),
                    labels: Vec::new(),
                    state,
                    payload: payload.filter(|_| state != VersionState::Destroyed),
                    created: old_time(&b["createTime"]).unwrap_or(r.created),
                    destroy_at: None,
                    destroyed: old_time(&b["destroyTime"]),
                    meta: json!({"etag": b["etag"], "checksum": b["clientSpecifiedPayloadChecksum"]}),
                }
            })
            .collect();
        let secret_state = Secret {
            versions,
            ..Secret::default()
        };
        if self.versions.adopt(sb, secret, secret_state).is_ok() {
            for r in old {
                crud.delete(sb, OLD_VERSION, &r.id);
            }
        }
    }

    /// Refuses the options that would need a scheduler or notifications, and turns `ttl` into
    /// the `expireTime` the real service reports.
    fn secret_options(&self, input: &mut OpInput) -> Result<(), CloudError> {
        for option in ["rotation", "topics"] {
            if !input.body[option].is_null() {
                return Err(invalid(format!("MCLE does not support Secret.{option}.")));
            }
        }
        if !input.body["ttl"].is_null() {
            let ttl = seconds(&input.body["ttl"])
                .filter(|s| (1..=3_153_600_000).contains(s))
                .ok_or_else(|| invalid("Secret.ttl is not a valid duration.".into()))?;
            let at = self.host.clock.now() + time::Duration::seconds(ttl);
            if let Some(body) = input.body.as_object_mut() {
                body.remove("ttl");
                body.insert("expireTime".into(), json!(mcle_cloud_gcp::ts(at)));
            }
            let mask = input.query.iter_mut().find(|(k, _)| k == "updateMask");
            if let Some((_, mask)) = mask {
                *mask = mask.replace("ttl", "expireTime");
            }
        } else if !input.body["expireTime"].is_null()
            && old_time(&input.body["expireTime"]).is_none()
        {
            return Err(invalid(
                "Secret.expireTime is not a valid timestamp.".into(),
            ));
        }
        Ok(())
    }

    /// Deletes a secret whose `expireTime` has passed, as the real service does.
    fn expire(&self, sb: &mcle_sdk::SandboxId, secret: &str) {
        for ty in ["secret", "location_secret"] {
            let crud = self.generic.engine();
            let expired = crud.get(sb, ty, secret).is_some_and(|r| {
                old_time(&r.body["expireTime"]).is_some_and(|t| t <= self.host.clock.now())
            });
            if expired {
                crud.delete(sb, ty, secret);
                self.migrate(sb, secret);
                self.versions.purge(sb, secret);
            }
        }
    }

    fn view(&self, secret: &str, v: &Version) -> Value {
        let mut out = json!({
            "name": format!("{secret}/versions/{}", v.id),
            "createTime": mcle_cloud_gcp::ts(v.created),
            "state": state_name(v.state),
            "replicationStatus": {"automatic": {}},
            "etag": v.meta["etag"],
            "clientSpecifiedPayloadChecksum": v.meta["checksum"].as_bool().unwrap_or(false),
        });
        if let Some(t) = v.destroyed {
            out["destroyTime"] = json!(mcle_cloud_gcp::ts(t));
        }
        if let Some(t) = v.destroy_at {
            out["scheduledDestroyTime"] = json!(mcle_cloud_gcp::ts(t));
        }
        out
    }

    fn etag(&self) -> Value {
        json!(format!("\"{}\"", self.host.ids.hex(12)))
    }

    /// The version a `versionsId` names: a number, `latest` (the newest), or an alias.
    fn resolve<'a>(&self, s: &'a Secret, secret: &Value, want: &str) -> Option<&'a Version> {
        if want == "latest" {
            return s.find(Selector::Latest);
        }
        if let Ok(n) = want.parse::<u64>() {
            return s.find(Selector::Seq(n));
        }
        let n = secret["versionAliases"][want]
            .as_str()
            .and_then(|n| n.parse().ok())
            .or_else(|| secret["versionAliases"][want].as_u64())?;
        s.find(Selector::Seq(n))
    }

    fn version_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let secret = secret_name(input);
        let secret_ty = if input.param("locationsId").is_some() {
            "location_secret"
        } else {
            "secret"
        };
        self.expire(sb, &secret);
        let Some(rec) = self.generic.engine().get(sb, secret_ty, &secret) else {
            return Err(not_found(&format!("Secret [{secret}]")));
        };
        self.migrate(sb, &secret);
        if op.ends_with(".addVersion") {
            let p = &input.body["payload"];
            let data = p["data"].as_str().unwrap_or_default();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|_| {
                    err(
                        ErrorKind::InvalidArgument,
                        "INVALID_ARGUMENT",
                        "Invalid value at 'payload.data': not valid base64.".into(),
                    )
                })?;
            let given = p["dataCrc32c"]
                .as_str()
                .and_then(|c| c.parse::<u64>().ok())
                .or_else(|| p["dataCrc32c"].as_u64());
            if given.is_some_and(|c| c != u64::from(crc32c(&bytes))) {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "INVALID_ARGUMENT",
                    "Checksum mismatch.".into(),
                ));
            }
            let (v, _) = self
                .versions
                .add_version(
                    sb,
                    &secret,
                    NewVersion {
                        id: None,
                        payload: json!({"data": data, "dataCrc32c": crc32c(&bytes).to_string()}),
                        labels: Vec::new(),
                        meta: json!({"etag": self.etag(), "checksum": given.is_some()}),
                    },
                    None,
                )
                .map_err(|e| engine_error(e, &secret))?;
            return Ok(OpOutput::json(self.view(&secret, &v)));
        }
        let s = self.versions.get(sb, &secret);
        if op.ends_with("versions.list") {
            let filter = input.query("filter").unwrap_or_default();
            let want_state = filter.split_whitespace().find_map(|t| {
                t.strip_prefix("state:")
                    .or_else(|| t.strip_prefix("state="))
            });
            let list: Vec<Value> = s
                .versions
                .iter()
                .rev()
                .filter(|v| want_state.is_none_or(|w| state_name(v.state).eq_ignore_ascii_case(w)))
                .map(|v| self.view(&secret, v))
                .collect();
            let mut out = json!({"totalSize": list.len()});
            if !list.is_empty() {
                out["versions"] = Value::Array(list);
            }
            return Ok(OpOutput::json(out));
        }
        let want = input.param("versionsId").unwrap_or_default();
        let missing = || not_found(&format!("Secret Version [{secret}/versions/{want}]"));
        let v = self.resolve(&s, &rec.body, want).ok_or_else(missing)?;
        let full = format!("{secret}/versions/{}", v.id);
        let id = v.id.clone();
        let updated = match op.rsplit('.').next().unwrap_or_default() {
            "get" => return Ok(OpOutput::json(self.view(&secret, v))),
            "access" => {
                if v.state != VersionState::Enabled {
                    return Err(precondition(format!(
                        "Secret Version [{full}] is in {} state.",
                        state_name(v.state)
                    )));
                }
                return Ok(OpOutput::json(json!({"name": full, "payload": v.payload})));
            }
            "enable" => self
                .versions
                .set_state(sb, &secret, &id, VersionState::Enabled),
            "disable" => self
                .versions
                .set_state(sb, &secret, &id, VersionState::Disabled),
            _ => {
                let at = seconds(&rec.body["versionDestroyTtl"])
                    .filter(|s| *s > 0)
                    .map(|s| self.host.clock.now() + time::Duration::seconds(s));
                self.versions.destroy_version(sb, &secret, &id, at)
            }
        }
        .map_err(|e| engine_error(e, &full))?;
        let v = self
            .versions
            .set_meta(sb, &secret, &updated.id, json!({"etag": self.etag()}))
            .map_err(|e| engine_error(e, &full))?;
        Ok(OpOutput::json(self.view(&secret, &v)))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc32c_matches_the_reference_value() {
        assert_eq!(super::crc32c(b"123456789"), 0xE306_9283);
    }
}
