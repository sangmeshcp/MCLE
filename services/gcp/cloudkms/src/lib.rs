#![forbid(unsafe_code)]

mod crypto;
#[path = "../gen/mod.rs"]
pub mod gen;

use crypto::{
    algorithm, bytes, check_crc, crc, enc, engine_error, invalid, not_found, precondition,
    purpose_allows, required, Use,
};
use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_kms::{KeySpec, KmsEngine, Message, Padding, SignAlg, VersionState};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const KEY: &str = "crypto_key";
const VERSION: &str = "crypto_key_version";
const JOB: &str = "import_job";
const KEYS: &str = "projects.locations.keyRings.cryptoKeys";

/// Cloud KMS. Key rings, keys, versions and import jobs are CRUD records; each key's
/// material is a kms engine key (`gcp/<key name>`) whose version ids are the version numbers.
pub struct CloudKms {
    generic: GenericCrudFacade,
    keys: KmsEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(CloudKms {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        keys: KmsEngine::new(host),
        host: host.clone(),
    })
}

fn ring_name(input: &OpInput) -> String {
    let p = |k| input.param(k).unwrap_or_default();
    format!(
        "projects/{}/locations/{}/keyRings/{}",
        p("projectsId"),
        p("locationsId"),
        p("keyRingsId")
    )
}

fn key_name(input: &OpInput) -> String {
    let key = input
        .param("cryptoKeysId")
        .or_else(|| input.query("cryptoKeyId"))
        .unwrap_or_default();
    format!("{}/cryptoKeys/{key}", ring_name(input))
}

fn material(key: &str) -> String {
    format!("gcp/{key}")
}

fn op_meta(name: &str) -> Result<&'static OpMeta, CloudError> {
    gen::OPS
        .iter()
        .find(|o| o.name == name)
        .ok_or_else(|| CloudError::internal(format!("missing op {name}")))
}

impl CloudKms {
    fn now(&self) -> String {
        mcle_cloud_gcp::ts(self.host.clock.now())
    }

    fn key(&self, ctx: &RequestContext, key: &str) -> Result<CrudRecord, CloudError> {
        self.generic
            .engine()
            .get(&ctx.sandbox, KEY, key)
            .ok_or_else(|| not_found(key))
    }

    fn version_records(&self, ctx: &RequestContext, key: &str) -> Vec<CrudRecord> {
        let parent = format!("{key}/cryptoKeyVersions/");
        self.generic
            .engine()
            .list(&ctx.sandbox, VERSION, &parent)
            .into_iter()
            .filter(|r| r.parent == parent)
            .collect()
    }

    /// Brings version records in line with the engine (scheduled destructions that came due)
    /// and refreshes the key's embedded primary.
    fn sync(&self, ctx: &RequestContext, key: &str) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let Some(k) = self.keys.get(sb, &material(key)) else {
            return Ok(());
        };
        let engine = self.generic.engine();
        for rec in self.version_records(ctx, key) {
            let Some(v) = k.version(&rec.name) else {
                continue;
            };
            if v.state == VersionState::Destroyed && rec.body["state"] != json!("DESTROYED") {
                let mut body = rec.body.clone();
                body["state"] = json!("DESTROYED");
                body["destroyEventTime"] = json!(mcle_cloud_gcp::ts(
                    v.destroyed.unwrap_or(self.host.clock.now())
                ));
                engine.replace(sb, rec, body)?;
            }
        }
        self.refresh_primary(ctx, key)
    }

    fn refresh_primary(&self, ctx: &RequestContext, key: &str) -> Result<(), CloudError> {
        let rec = self.key(ctx, key)?;
        let Some(id) = rec.body["primary"]["name"].as_str() else {
            return Ok(());
        };
        let current = self.generic.engine().get(&ctx.sandbox, VERSION, id);
        if let Some(v) = current.filter(|v| v.body != rec.body["primary"]) {
            let mut body = rec.body.clone();
            body["primary"] = v.body;
            self.generic.engine().replace(&ctx.sandbox, rec, body)?;
        }
        Ok(())
    }

    /// A new version record for the engine version `id`.
    fn version_record(
        &self,
        ctx: &RequestContext,
        key: &str,
        id: &str,
        algorithm: &Value,
        protection: &Value,
        extra: Value,
    ) -> Result<Value, CloudError> {
        let parent = format!("{key}/cryptoKeyVersions/");
        let now = self.now();
        let mut version = json!({
            "name": format!("{parent}{id}"),
            "state": "ENABLED",
            "protectionLevel": protection,
            "algorithm": algorithm,
            "createTime": now,
            "generateTime": now,
        });
        if let (Some(v), Some(e)) = (version.as_object_mut(), extra.as_object()) {
            v.extend(e.clone());
        }
        let t = CrudTarget {
            id: format!("{parent}{id}"),
            name: id.to_string(),
            parent,
        };
        self.generic
            .engine()
            .create(&ctx.sandbox, VERSION, &t, version.clone())?;
        Ok(version)
    }

    fn get(
        &self,
        ctx: &RequestContext,
        op: &str,
        mut input: OpInput,
        params: &[(&str, String)],
    ) -> Result<OpOutput, CloudError> {
        for (k, v) in params {
            input.path_params.retain(|(p, _)| p != k);
            input.path_params.push((k.to_string(), v.clone()));
        }
        input.body = Value::Null;
        self.generic.serve_now(ctx, op_meta(op)?, input)
    }

    fn create_key(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let key = key_name(&input);
        if !input.body.is_object() {
            input.body = json!({});
        }
        let purpose = input.body["purpose"]
            .as_str()
            .unwrap_or("ENCRYPT_DECRYPT")
            .to_string();
        let tmpl = &mut input.body["versionTemplate"];
        if tmpl["algorithm"].is_null() {
            if purpose != "ENCRYPT_DECRYPT" {
                return Err(invalid(
                    "The request must specify version_template.algorithm for this purpose.",
                ));
            }
            tmpl["algorithm"] = json!("GOOGLE_SYMMETRIC_ENCRYPTION");
        }
        if tmpl["protectionLevel"].is_null() {
            tmpl["protectionLevel"] = json!("SOFTWARE");
        }
        let alg = tmpl["algorithm"].clone();
        let protection = tmpl["protectionLevel"].clone();
        let (spec, u) = algorithm(alg.as_str().unwrap_or_default())?;
        if !purpose_allows(&purpose, u) {
            return Err(invalid(format!(
                "Algorithm {} is not compatible with purpose {purpose}.",
                alg.as_str().unwrap_or_default()
            )));
        }
        let out = self.generic.serve_now(ctx, meta, input.clone())?;
        let sb = &ctx.sandbox;
        let skip = input.query("skipInitialVersionCreation") == Some("true");
        let created = if skip {
            self.keys
                .create_empty(sb, &material(&key), spec)
                .map(|_| None)
        } else {
            self.keys.create(sb, &material(&key), spec, None).map(Some)
        };
        let created = match created {
            Ok(c) => c,
            Err(e) => {
                self.generic.engine().delete(sb, KEY, &key);
                return Err(engine_error(e, &key));
            }
        };
        let Some(v) = created else {
            return Ok(out);
        };
        let version = self.version_record(ctx, &key, &v.id, &alg, &protection, json!({}))?;
        if purpose == "ENCRYPT_DECRYPT" {
            let rec = self.key(ctx, &key)?;
            let mut body = rec.body.clone();
            body["primary"] = version;
            self.generic.engine().replace(sb, rec, body)?;
        }
        let id = input.query("cryptoKeyId").unwrap_or_default().to_string();
        self.get(ctx, &format!("{KEYS}.get"), input, &[("cryptoKeysId", id)])
    }

    fn version_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let key = key_name(&input);
        let n = input
            .param("cryptoKeyVersionsId")
            .unwrap_or_default()
            .to_string();
        let name = format!("{key}/cryptoKeyVersions/{n}");
        let sb = &ctx.sandbox;
        let engine = self.generic.engine();
        let mat = material(&key);
        let rec = engine
            .get(sb, VERSION, &name)
            .ok_or_else(|| not_found(&name))?;
        let mut body = rec.body.clone();
        match op {
            "destroy" => {
                if matches!(
                    body["state"].as_str(),
                    Some("DESTROYED" | "DESTROY_SCHEDULED")
                ) {
                    return Err(precondition(format!(
                        "{name} is already {}.",
                        body["state"].as_str().unwrap_or_default()
                    )));
                }
                let secs = self.key(ctx, &key)?.body["destroyScheduledDuration"]
                    .as_str()
                    .and_then(|d| d.trim_end_matches('s').parse::<f64>().ok())
                    .unwrap_or(2_592_000.0) as i64;
                let at = self.host.clock.now() + time::Duration::seconds(secs);
                self.keys
                    .schedule_destroy(sb, &mat, &n, Some(at))
                    .map_err(|e| engine_error(e, &name))?;
                body["state"] = json!("DESTROY_SCHEDULED");
                body["destroyTime"] = json!(mcle_cloud_gcp::ts(at));
            }
            "restore" => {
                if body["state"] != json!("DESTROY_SCHEDULED") {
                    return Err(precondition(format!(
                        "{name} is not scheduled for destruction."
                    )));
                }
                self.keys
                    .cancel_destroy(sb, &mat, &n)
                    .map_err(|e| engine_error(e, &name))?;
                body["state"] = json!("DISABLED");
                body.as_object_mut().map(|o| o.remove("destroyTime"));
            }
            _ => {
                let mask = input.query("updateMask").unwrap_or("state");
                if mask.split(',').any(|f| f.trim() == "state") {
                    let enable = match input.body["state"].as_str() {
                        Some("ENABLED") => true,
                        Some("DISABLED") => false,
                        other => {
                            return Err(invalid(format!(
                                "Cannot set the state of {name} to {}.",
                                other.unwrap_or("STATE_UNSPECIFIED")
                            )))
                        }
                    };
                    if !matches!(body["state"].as_str(), Some("ENABLED" | "DISABLED")) {
                        return Err(precondition(format!(
                            "{name} is not enabled or disabled, current state is: {}.",
                            body["state"].as_str().unwrap_or_default()
                        )));
                    }
                    self.keys
                        .set_enabled(sb, &mat, &n, enable)
                        .map_err(|e| engine_error(e, &name))?;
                    body["state"] = json!(if enable { "ENABLED" } else { "DISABLED" });
                }
            }
        }
        engine.replace(sb, rec, body.clone())?;
        self.refresh_primary(ctx, &key)?;
        Ok(OpOutput::json(body))
    }

    /// The version a request addresses: the named one, or the key's primary.
    fn resolve(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(String, String, Value, Use), CloudError> {
        let key = key_name(input);
        self.sync(ctx, &key)?;
        let rec = self.key(ctx, &key)?;
        let n = match input.param("cryptoKeyVersionsId") {
            Some(n) => n.to_string(),
            None => rec.body["primary"]["name"]
                .as_str()
                .and_then(|p| p.rsplit('/').next())
                .map(str::to_string)
                .ok_or_else(|| precondition(format!("{key} has no primary version.")))?,
        };
        let name = format!("{key}/cryptoKeyVersions/{n}");
        let v = self
            .generic
            .engine()
            .get(&ctx.sandbox, VERSION, &name)
            .ok_or_else(|| not_found(&name))?;
        let (_, u) = algorithm(v.body["algorithm"].as_str().unwrap_or_default())?;
        Ok((key, n, v.body, u))
    }

    fn crypto_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let b = &input.body;
        if op == "decrypt" {
            let key = key_name(input);
            self.sync(ctx, &key)?;
            self.key(ctx, &key)?;
            let ct = required(b, "ciphertext")?;
            let aad = bytes(b, "additionalAuthenticatedData")?;
            check_crc(b, "ciphertext", &ct)?;
            check_crc(b, "additionalAuthenticatedData", &aad)?;
            let owner = mcle_engine_kms::KmsEngine::ciphertext_key(&ct)
                .filter(|(k, _, _)| *k == material(&key))
                .ok_or_else(|| invalid("Decryption failed: the ciphertext is invalid."))?;
            let d = self
                .keys
                .decrypt(sb, &ct, &aad)
                .map_err(|e| engine_error(e, &format!("{key}/cryptoKeyVersions/{}", owner.1)))?;
            let primary = self.key(ctx, &key)?.body["primary"]["name"]
                .as_str()
                .is_some_and(|p| p.ends_with(&format!("/{}", d.version)));
            return Ok(json!({
                "plaintext": enc(&d.plaintext),
                "plaintextCrc32c": crc(&d.plaintext),
                "usedPrimary": primary,
                "protectionLevel": "SOFTWARE",
            }));
        }
        let (key, n, version, u) = self.resolve(ctx, input)?;
        let name = format!("{key}/cryptoKeyVersions/{n}");
        let mat = material(&key);
        let fail = |e| engine_error(e, &name);
        let wrong = || {
            precondition(format!(
                "{name} has algorithm {}, which does not support {op}.",
                version["algorithm"].as_str().unwrap_or_default()
            ))
        };
        let protection = version["protectionLevel"].clone();
        Ok(match op {
            "encrypt" => {
                if u != Use::Symmetric {
                    return Err(wrong());
                }
                let pt = required(b, "plaintext")?;
                let aad = bytes(b, "additionalAuthenticatedData")?;
                if pt.len() > 64 * 1024 {
                    return Err(invalid("The plaintext must be at most 64 KiB."));
                }
                let v1 = check_crc(b, "plaintext", &pt)?;
                let v2 = check_crc(b, "additionalAuthenticatedData", &aad)?;
                let ct = self
                    .keys
                    .encrypt(sb, &mat, Some(&n), &pt, &aad)
                    .map_err(fail)?;
                json!({
                    "name": name,
                    "ciphertext": enc(&ct),
                    "ciphertextCrc32c": crc(&ct),
                    "verifiedPlaintextCrc32c": v1,
                    "verifiedAdditionalAuthenticatedDataCrc32c": v2,
                    "protectionLevel": protection,
                })
            }
            "asymmetricSign" => {
                let alg = match u {
                    Use::Sign { pss: true, hash } => SignAlg::RsaPss(hash),
                    Use::Sign { pss: false, hash } => SignAlg::RsaPkcs1(hash),
                    Use::Ecdsa(hash) => SignAlg::Ecdsa(hash),
                    _ => return Err(wrong()),
                };
                let (msg, verified_digest, verified_data);
                let data;
                let digest;
                if !b["data"].is_null() {
                    data = required(b, "data")?;
                    verified_data = check_crc(b, "data", &data)?;
                    verified_digest = false;
                    msg = Message::Raw(&data);
                } else {
                    let field = match alg.hash() {
                        mcle_engine_kms::Hash::Sha384 => "sha384",
                        mcle_engine_kms::Hash::Sha512 => "sha512",
                        _ => "sha256",
                    };
                    digest = required(&b["digest"], field)
                        .map_err(|_| invalid(format!("digest.{field} is required.")))?;
                    verified_digest = check_crc(b, "digest", &digest)?;
                    verified_data = false;
                    msg = Message::Digest(&digest);
                }
                let sig = self.keys.sign(sb, &mat, Some(&n), alg, msg).map_err(fail)?;
                json!({
                    "name": name,
                    "signature": enc(&sig),
                    "signatureCrc32c": crc(&sig),
                    "verifiedDigestCrc32c": verified_digest,
                    "verifiedDataCrc32c": verified_data,
                    "protectionLevel": protection,
                })
            }
            "asymmetricDecrypt" => {
                let Use::Decrypt(h) = u else {
                    return Err(wrong());
                };
                let ct = required(b, "ciphertext")?;
                let verified = check_crc(b, "ciphertext", &ct)?;
                let pt = self
                    .keys
                    .rsa_decrypt(sb, &mat, Some(&n), Padding::Oaep(h), &ct)
                    .map_err(|e| match e {
                        mcle_engine_kms::KmsError::NotEnabled(_) => fail(e),
                        _ => invalid("Decryption failed: the ciphertext is invalid."),
                    })?;
                json!({
                    "plaintext": enc(&pt),
                    "plaintextCrc32c": crc(&pt),
                    "verifiedCiphertextCrc32c": verified,
                    "protectionLevel": protection,
                })
            }
            "getPublicKey" => {
                if matches!(u, Use::Symmetric | Use::Mac(_)) {
                    return Err(wrong());
                }
                if version["state"] != json!("ENABLED") && version["state"] != json!("DISABLED") {
                    return Err(precondition(format!(
                        "{name} is not enabled, current state is: {}.",
                        version["state"].as_str().unwrap_or_default()
                    )));
                }
                let pk = self.keys.public_key(sb, &mat, Some(&n)).map_err(fail)?;
                let pem = pk.pem();
                json!({
                    "pem": pem,
                    "pemCrc32c": crc(pem.as_bytes()),
                    "algorithm": version["algorithm"],
                    "name": name,
                    "protectionLevel": protection,
                })
            }
            "macSign" | "macVerify" => {
                let Use::Mac(h) = u else {
                    return Err(wrong());
                };
                let data = required(b, "data")?;
                let verified_data = check_crc(b, "data", &data)?;
                let mac = self.keys.mac(sb, &mat, Some(&n), h, &data).map_err(fail)?;
                if op == "macSign" {
                    json!({
                        "name": name,
                        "mac": enc(&mac),
                        "macCrc32c": crc(&mac),
                        "verifiedDataCrc32c": verified_data,
                        "protectionLevel": protection,
                    })
                } else {
                    let given = required(b, "mac")?;
                    let verified_mac = check_crc(b, "mac", &given)?;
                    let ok = mac.len() == given.len()
                        && mac.iter().zip(&given).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0;
                    json!({
                        "name": name,
                        "success": ok,
                        "verifiedSuccessIntegrity": true,
                        "verifiedDataCrc32c": verified_data,
                        "verifiedMacCrc32c": verified_mac,
                        "protectionLevel": protection,
                    })
                }
            }
            _ => return Err(CloudError::not_implemented("cloudkms", op)),
        })
    }

    fn update_primary(&self, ctx: &RequestContext, input: OpInput) -> Result<OpOutput, CloudError> {
        let key = key_name(&input);
        let rec = self.key(ctx, &key)?;
        if rec.body["purpose"] != json!("ENCRYPT_DECRYPT") {
            return Err(precondition(format!(
                "{key} does not have purpose ENCRYPT_DECRYPT."
            )));
        }
        let n = input.body["cryptoKeyVersionId"]
            .as_str()
            .ok_or_else(|| invalid("cryptoKeyVersionId is required."))?
            .to_string();
        let name = format!("{key}/cryptoKeyVersions/{n}");
        let v = self
            .generic
            .engine()
            .get(&ctx.sandbox, VERSION, &name)
            .ok_or_else(|| not_found(&name))?;
        if v.body["state"] != json!("ENABLED") {
            return Err(precondition(format!(
                "{name} is not enabled, current state is: {}.",
                v.body["state"].as_str().unwrap_or_default()
            )));
        }
        self.keys
            .set_primary(&ctx.sandbox, &material(&key), &n)
            .map_err(|e| engine_error(e, &name))?;
        let mut body = rec.body.clone();
        body["primary"] = v.body;
        self.generic.engine().replace(&ctx.sandbox, rec, body)?;
        let id = input.param("cryptoKeysId").unwrap_or_default().to_string();
        self.get(ctx, &format!("{KEYS}.get"), input, &[("cryptoKeysId", id)])
    }

    fn add_version(&self, ctx: &RequestContext, input: OpInput) -> Result<OpOutput, CloudError> {
        let key = key_name(&input);
        let rec = self.key(ctx, &key)?;
        let tmpl = &rec.body["versionTemplate"];
        let sb = &ctx.sandbox;
        let mat = material(&key);
        let created = match self.keys.add_version(sb, &mat, None, false) {
            Err(mcle_engine_kms::KmsError::NoSuchKey) => {
                let (spec, _) = algorithm(tmpl["algorithm"].as_str().unwrap_or_default())?;
                self.keys.create(sb, &mat, spec, None)
            }
            other => other,
        }
        .map_err(|e| engine_error(e, &key))?;
        let v = self.version_record(
            ctx,
            &key,
            &created.id,
            &tmpl["algorithm"],
            &tmpl["protectionLevel"],
            json!({}),
        )?;
        if rec.body["primary"].is_null() && rec.body["purpose"] == json!("ENCRYPT_DECRYPT") {
            self.keys
                .set_primary(sb, &mat, &created.id)
                .map_err(|e| engine_error(e, &key))?;
            let mut body = rec.body.clone();
            body["primary"] = v.clone();
            self.generic.engine().replace(sb, rec, body)?;
        }
        Ok(OpOutput::json(v))
    }

    fn create_job(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.query("importJobId").unwrap_or_default().to_string();
        let name = format!("{}/importJobs/{id}", ring_name(&input));
        let bits = match input.body["importMethod"].as_str() {
            Some("RSA_OAEP_3072_SHA256") => 3072,
            Some("RSA_OAEP_4096_SHA256") => 4096,
            Some(other) => {
                return Err(invalid(format!(
                    "The import method {other} is not supported by this emulator; use RSA_OAEP_3072_SHA256 or RSA_OAEP_4096_SHA256."
                )))
            }
            None => return Err(invalid("importMethod is required.")),
        };
        if input.body["protectionLevel"].is_null() {
            return Err(invalid("protectionLevel is required."));
        }
        let sb = &ctx.sandbox;
        self.keys
            .create(sb, &material(&name), KeySpec::Rsa(bits), None)
            .map_err(|e| engine_error(e, &name))?;
        let pem = self
            .keys
            .public_key(sb, &material(&name), None)
            .map_err(|e| engine_error(e, &name))?
            .pem();
        let now = self.host.clock.now();
        input.body["state"] = json!("ACTIVE");
        input.body["publicKey"] = json!({ "pem": pem });
        input.body["generateTime"] = json!(mcle_cloud_gcp::ts(now));
        input.body["expireTime"] = json!(mcle_cloud_gcp::ts(now + time::Duration::days(3)));
        let out = self.generic.serve_now(ctx, meta, input);
        if out.is_err() {
            self.keys.delete(sb, &material(&name));
        }
        out
    }

    /// Imports wrapped material as a new version (or into the named one).
    fn import(&self, ctx: &RequestContext, input: OpInput) -> Result<OpOutput, CloudError> {
        let key = key_name(&input);
        let rec = self.key(ctx, &key)?;
        let b = &input.body;
        let sb = &ctx.sandbox;
        let job_name = b["importJob"]
            .as_str()
            .ok_or_else(|| invalid("importJob is required."))?;
        let job = self
            .generic
            .engine()
            .get(sb, JOB, job_name)
            .ok_or_else(|| not_found(job_name))?;
        let expired = job.body["expireTime"]
            .as_str()
            .and_then(|t| {
                time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
            })
            .is_some_and(|t| t <= self.host.clock.now());
        if expired {
            return Err(precondition(format!("{job_name} has expired.")));
        }
        let alg = b["algorithm"]
            .as_str()
            .ok_or_else(|| invalid("algorithm is required."))?;
        let (spec, _) = algorithm(alg)?;
        let wrapped = if b["wrappedKey"].is_null() {
            required(b, "rsaAesWrappedKey")?
        } else {
            required(b, "wrappedKey")?
        };
        let raw = self
            .keys
            .rsa_decrypt(
                sb,
                &material(job_name),
                None,
                Padding::Oaep(mcle_engine_kms::Hash::Sha256),
                &wrapped,
            )
            .map_err(|_| {
                invalid("The wrapped key could not be unwrapped with the import job's key.")
            })?;
        let mat = material(&key);
        let target = b["cryptoKeyVersion"].as_str().map(str::to_string);
        let extra = json!({
            "importJob": job_name,
            "importTime": self.now(),
        });
        let version = match target {
            Some(name) => {
                let n = name.rsplit('/').next().unwrap_or_default().to_string();
                let v = self
                    .generic
                    .engine()
                    .get(sb, VERSION, &name)
                    .ok_or_else(|| not_found(&name))?;
                if v.body["state"] != json!("DESTROYED") || v.body["importJob"].is_null() {
                    return Err(precondition(format!(
                        "{name} must be a destroyed, previously imported version."
                    )));
                }
                self.keys
                    .reimport(sb, &mat, &n, raw)
                    .map_err(|e| engine_error(e, &name))?;
                let mut body = v.body.clone();
                body["state"] = json!("ENABLED");
                for k in ["destroyTime", "destroyEventTime"] {
                    body.as_object_mut().map(|o| o.remove(k));
                }
                body["importTime"] = extra["importTime"].clone();
                self.generic.engine().replace(sb, v, body.clone())?;
                body
            }
            None => {
                let created = match self.keys.add_version(sb, &mat, Some(raw.clone()), false) {
                    Err(mcle_engine_kms::KmsError::NoSuchKey) => {
                        self.keys.create(sb, &mat, spec, Some(raw))
                    }
                    other => other,
                }
                .map_err(|e| engine_error(e, &key))?;
                self.version_record(
                    ctx,
                    &key,
                    &created.id,
                    &json!(alg),
                    &rec.body["versionTemplate"]["protectionLevel"],
                    extra,
                )?
            }
        };
        if rec.body["primary"].is_null() && rec.body["purpose"] == json!("ENCRYPT_DECRYPT") {
            let n = version["name"]
                .as_str()
                .and_then(|n| n.rsplit('/').next())
                .unwrap_or_default();
            self.keys
                .set_primary(sb, &mat, n)
                .map_err(|e| engine_error(e, &key))?;
            let mut body = rec.body.clone();
            body["primary"] = version.clone();
            self.generic.engine().replace(sb, rec, body)?;
        } else {
            self.refresh_primary(ctx, &key)?;
        }
        Ok(OpOutput::json(version))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
// Making a key can take a while: waiting for this one leaves the worker free.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[async_trait::async_trait]
impl ServiceFacade for CloudKms {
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
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = TURN.lock().await;
        crypto::enum_names(&mut input.body);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = self
                .generic
                .engine()
                .list_all_with_id_prefix(&ctx.sandbox, &name)
                .iter()
                .any(|r| r.id == name);
            if !exists {
                return Err(CloudError::new(
                    ErrorKind::NotFound,
                    format!("Resource '{name}' was not found"),
                )
                .with_code("NOT_FOUND"));
            }
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        if meta.name == "projects.locations.generateRandomBytes" {
            let n = input.body["lengthBytes"].as_u64().unwrap_or(0);
            if !(8..=1024).contains(&n) {
                return Err(invalid("lengthBytes must be between 8 and 1024."));
            }
            let data = self
                .keys
                .random(n as usize)
                .map_err(|e| engine_error(e, "random"))?;
            return Ok(OpOutput::json(
                json!({"data": enc(&data), "dataCrc32c": crc(&data)}),
            ));
        }
        if meta.name == "projects.locations.keyRings.importJobs.create" {
            return self.create_job(ctx, meta, input);
        }
        match meta.name.strip_prefix(KEYS) {
            Some(".create") => self.create_key(ctx, meta, input),
            Some(".updatePrimaryVersion") => self.update_primary(ctx, input),
            Some(".cryptoKeyVersions.create") => self.add_version(ctx, input),
            Some(".cryptoKeyVersions.import") => self.import(ctx, input),
            Some(".cryptoKeyVersions.destroy") => self.version_op(ctx, "destroy", input),
            Some(".cryptoKeyVersions.restore") => self.version_op(ctx, "restore", input),
            Some(".cryptoKeyVersions.patch") => self.version_op(ctx, "patch", input),
            Some(
                op @ (".encrypt"
                | ".decrypt"
                | ".cryptoKeyVersions.asymmetricSign"
                | ".cryptoKeyVersions.asymmetricDecrypt"
                | ".cryptoKeyVersions.getPublicKey"
                | ".cryptoKeyVersions.macSign"
                | ".cryptoKeyVersions.macVerify"),
            ) => {
                let op = op.rsplit('.').next().unwrap_or_default();
                Ok(OpOutput::json(self.crypto_op(ctx, op, &input)?))
            }
            Some(".get" | ".cryptoKeyVersions.get" | ".cryptoKeyVersions.list") => {
                self.sync(ctx, &key_name(&input))?;
                self.generic.serve_now(ctx, meta, input)
            }
            Some(".list") => {
                let ring = ring_name(&input);
                let keys: Vec<String> = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, KEY, &ring)
                    .into_iter()
                    .map(|r| r.id)
                    .collect();
                for k in keys {
                    self.sync(ctx, &k)?;
                }
                self.generic.serve_now(ctx, meta, input)
            }
            _ => self.generic.serve_now(ctx, meta, input),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crypto::state_name;

    #[test]
    fn algorithms_map_to_engine_specs() {
        assert_eq!(
            algorithm("RSA_SIGN_PSS_3072_SHA256").unwrap(),
            (
                KeySpec::Rsa(3072),
                Use::Sign {
                    pss: true,
                    hash: mcle_engine_kms::Hash::Sha256
                }
            )
        );
        assert_eq!(algorithm("HMAC_SHA512").unwrap().0, KeySpec::Hmac(512));
        assert!(algorithm("EC_SIGN_SECP256K1_SHA256").is_err());
        assert_eq!(
            state_name(VersionState::PendingDestruction),
            "DESTROY_SCHEDULED"
        );
    }
}
