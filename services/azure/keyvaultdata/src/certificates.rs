//! Certificates: self-signed or awaiting a merge, each with the key and secret that share its
//! name and version, and the issuers a vault knows.

use super::{keys, x509, KeyVaultData, View, CERTIFICATE, CERTIFICATES, KEYS, RETENTION_DAYS};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use mcle_engine_kms::KeySpec;
use mcle_engine_secrets::{NewVersion, VersionState};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use rcgen::{
    CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose, SanType,
};
use serde_json::{json, Map, Value};
use time::{Duration, OffsetDateTime};

const ISSUER: &str = "kv_certificate_issuer";
const PKCS12: &str = "application/x-pkcs12";
const PEM: &str = "application/x-pem-file";

fn bad(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadParameter")
}

fn crypto(e: rcgen::Error) -> CloudError {
    bad(format!("The certificate could not be created: {e}."))
}

fn pending_not_found(name: &str) -> CloudError {
    CloudError::not_found(format!("Pending certificate not found: {name}"))
        .with_code("PendingCertificateNotFound")
}

/// `CN=a,O=b`, with values optionally quoted.
fn distinguished_name(subject: &str, params: &mut CertificateParams) -> Result<(), CloudError> {
    let mut parts = Vec::new();
    let (mut part, mut quoted) = (String::new(), false);
    for c in subject.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => parts.push(std::mem::take(&mut part)),
            c => part.push(c),
        }
    }
    parts.push(part);
    for p in parts.iter().filter(|p| !p.trim().is_empty()) {
        let (k, v) = p
            .split_once('=')
            .ok_or_else(|| bad("The subject name is invalid."))?;
        let kind = match k.trim().to_ascii_uppercase().as_str() {
            "CN" => DnType::CommonName,
            "O" => DnType::OrganizationName,
            "OU" => DnType::OrganizationalUnitName,
            "L" => DnType::LocalityName,
            "S" | "ST" => DnType::StateOrProvinceName,
            "C" => DnType::CountryName,
            other => {
                return Err(bad(format!(
                    "The subject attribute '{other}' is not supported by this emulator."
                )))
            }
        };
        params.distinguished_name.push(kind, v.trim());
    }
    Ok(())
}

fn key_usage(name: &str) -> Result<KeyUsagePurpose, CloudError> {
    Ok(match name {
        "digitalSignature" => KeyUsagePurpose::DigitalSignature,
        "nonRepudiation" => KeyUsagePurpose::ContentCommitment,
        "keyEncipherment" => KeyUsagePurpose::KeyEncipherment,
        "dataEncipherment" => KeyUsagePurpose::DataEncipherment,
        "keyAgreement" => KeyUsagePurpose::KeyAgreement,
        "keyCertSign" => KeyUsagePurpose::KeyCertSign,
        "cRLSign" => KeyUsagePurpose::CrlSign,
        "encipherOnly" => KeyUsagePurpose::EncipherOnly,
        "decipherOnly" => KeyUsagePurpose::DecipherOnly,
        other => return Err(bad(format!("The key usage '{other}' is invalid."))),
    })
}

/// The certificate a policy describes, without a key.
fn parameters(policy: &Value, now: OffsetDateTime) -> Result<CertificateParams, CloudError> {
    let x = &policy["x509_props"];
    let strings = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    let mut params = CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    let subject = x["subject"].as_str().unwrap_or_default();
    distinguished_name(subject, &mut params)?;
    let text = |s: String| {
        s.try_into()
            .map_err(|_| bad("A subject alternative name is invalid."))
    };
    for name in strings(&x["sans"]["dns_names"]) {
        params.subject_alt_names.push(SanType::DnsName(text(name)?));
    }
    for name in strings(&x["sans"]["emails"]) {
        params
            .subject_alt_names
            .push(SanType::Rfc822Name(text(name)?));
    }
    for name in strings(&x["sans"]["upns"]) {
        // 1.3.6.1.4.1.311.20.2.3, the user principal name.
        params.subject_alt_names.push(SanType::OtherName((
            vec![1, 3, 6, 1, 4, 1, 311, 20, 2, 3],
            rcgen::OtherNameValue::Utf8String(name),
        )));
    }
    if subject.is_empty() && params.subject_alt_names.is_empty() {
        return Err(bad(
            "The policy needs a subject or subject alternative names.",
        ));
    }
    for u in strings(&x["key_usage"]) {
        params.key_usages.push(key_usage(&u)?);
    }
    for oid in strings(&x["ekus"]) {
        let arcs: Option<Vec<u64>> = oid.split('.').map(|a| a.parse().ok()).collect();
        let arcs =
            arcs.ok_or_else(|| bad(format!("The enhanced key usage '{oid}' is invalid.")))?;
        params
            .extended_key_usages
            .push(ExtendedKeyUsagePurpose::Other(arcs));
    }
    let months = x["validity_months"].as_i64().unwrap_or(12);
    if !(1..=1200).contains(&months) {
        return Err(bad("The validity in months is invalid."));
    }
    let start = now.replace_nanosecond(0).unwrap_or(now);
    params.not_before = start - Duration::minutes(10);
    // Mean Gregorian month.
    params.not_after = start + Duration::seconds(months * 2_629_746);
    Ok(params)
}

fn key_spec(policy: &Value) -> Result<(String, KeySpec), CloudError> {
    let k = &policy["key_props"];
    let kty = k["kty"].as_str().unwrap_or("RSA").to_string();
    let spec = keys::spec(&kty, k["key_size"].as_u64(), k["crv"].as_str())?;
    Ok((kty, spec))
}

/// The stored policy: what the request gives over the previous one or Key Vault's defaults.
fn policy(given: &Value, previous: Option<&Value>, now: i64) -> Value {
    let mut p = previous.cloned().unwrap_or_else(|| {
        json!({
            "key_props": {"exportable": true, "kty": "RSA", "key_size": 2048, "reuse_key": false},
            "secret_props": {"contentType": PKCS12},
            "x509_props": {"ekus": ["1.3.6.1.5.5.7.3.1", "1.3.6.1.5.5.7.3.2"],
                "key_usage": ["digitalSignature", "keyEncipherment"], "validity_months": 12},
            "lifetime_actions": [{"trigger": {"lifetime_percentage": 80},
                "action": {"action_type": "EmailContacts"}}],
            "issuer": {"name": "Self"},
            "attributes": {"enabled": true, "created": now},
        })
    });
    if let Some(given) = given.as_object() {
        for (k, v) in given {
            match (p[k].is_object(), v.as_object()) {
                (true, Some(fields)) => {
                    for (f, v) in fields.iter().filter(|f| !f.1.is_null()) {
                        p[k][f] = v.clone();
                    }
                }
                _ if !v.is_null() => p[k] = v.clone(),
                _ => {}
            }
        }
    }
    p["attributes"]["updated"] = json!(now);
    p
}

/// A certificate ready to store: its chain (leaf first) and private key, both DER.
struct Issued {
    chain: Vec<Vec<u8>>,
    key: Vec<u8>,
}

impl KeyVaultData {
    fn render_policy(base: &str, name: &str, record: &Value) -> Value {
        let mut p = record.clone();
        p["id"] = json!(format!("{base}/certificates/{name}/policy"));
        p
    }

    pub(super) fn bundle(view: &View, name: &str, record: &CrudRecord, v: &Value) -> Value {
        let version = v["version"].as_str().unwrap_or_default();
        let base = view.base;
        let mut out = json!({
            "id": format!("{base}/certificates/{name}/{version}"),
            "kid": format!("{base}/keys/{name}/{version}"),
            "sid": format!("{base}/secrets/{name}/{version}"),
            "x5t": v["x5t"],
            "cer": v["cer"],
            "attributes": v["attributes"],
            "policy": Self::render_policy(base, name, &record.body["policy"]),
        });
        if !v["tags"].is_null() {
            out["tags"] = v["tags"].clone();
        }
        out
    }

    fn certificate_item(view: &View, name: &str, v: &Value, versioned: bool) -> Value {
        let mut id = format!("{}/certificates/{name}", view.base);
        if versioned {
            id = format!("{id}/{}", v["version"].as_str().unwrap_or_default());
        }
        let mut out = json!({"id": id, "x5t": v["x5t"], "attributes": v["attributes"]});
        if !v["tags"].is_null() {
            out["tags"] = v["tags"].clone();
        }
        out
    }

    fn operation(view: &View, name: &str, pending: &Value) -> Value {
        let mut out = json!({
            "id": format!("{}/certificates/{name}/pending", view.base),
            "issuer": pending["issuer"],
            "csr": pending["csr"],
            "cancellation_requested": pending["cancelled"] == true,
            "status": pending["status"],
            "request_id": pending["request_id"],
        });
        if pending["status"] == "completed" {
            out["target"] = json!(format!("{}/certificates/{name}", view.base));
        }
        out
    }

    fn certificate_name_free(
        &self,
        ctx: &RequestContext,
        vault: &str,
        name: &str,
    ) -> Result<(), CloudError> {
        if self
            .record(ctx, vault, CERTIFICATES, name)
            .is_some_and(|r| !r.body["deleted"].is_null())
        {
            return Err(CloudError::conflict(format!(
                "Certificate {name} is currently in a deleted but recoverable state, and its name cannot be reused; in this state, the certificate can only be recovered or purged."
            ))
            .with_code("Conflict"));
        }
        let unmanaged = |kind| {
            self.record(ctx, vault, kind, name)
                .is_some_and(|r| r.body["managed"] != true)
        };
        if unmanaged(KEYS) || unmanaged(super::SECRETS) {
            return Err(CloudError::conflict(format!(
                "A key or secret named {name} already exists in this vault."
            ))
            .with_code("Conflict"));
        }
        Ok(())
    }

    /// Creates or updates the certificate record, applying `change` to its body.
    fn upsert_certificate(
        &self,
        ctx: &RequestContext,
        vault: &str,
        name: &str,
        change: impl FnOnce(&mut Value),
    ) -> Result<CrudRecord, CloudError> {
        let engine = self.engine();
        let sb = &ctx.sandbox;
        match self.record(ctx, vault, CERTIFICATES, name) {
            Some(r) => {
                let mut body = r.body.clone();
                change(&mut body);
                engine.replace(sb, r, body)
            }
            None => {
                let t = CrudTarget {
                    id: Self::record_id(vault, CERTIFICATES, name),
                    name: name.to_string(),
                    parent: format!("vault:{}/certificates/", vault.to_ascii_lowercase()),
                };
                let mut body = json!({"name": name, "versions": []});
                change(&mut body);
                engine
                    .create(sb, CERTIFICATE, &t, body)?
                    .ok_or_else(|| CloudError::conflict("The certificate already exists."))
            }
        }
    }

    /// Stores one version with its key and secret.
    #[allow(clippy::too_many_arguments)]
    fn store_certificate(
        &self,
        ctx: &RequestContext,
        vault: &str,
        name: &str,
        issued: &Issued,
        policy: &Value,
        attributes: &Value,
        tags: &Value,
    ) -> Result<(CrudRecord, Value), CloudError> {
        let sb = &ctx.sandbox;
        let leaf = issued
            .chain
            .first()
            .ok_or_else(|| bad("No certificate was given."))?;
        let parsed = x509::certificate(leaf).ok_or_else(|| bad("The certificate is invalid."))?;
        let version = self.host.ids.hex(32);
        let (kty, spec) = key_spec(policy)?;
        let material = Self::material(vault, name, &version);
        self.keys
            .create(sb, &material, spec, Some(issued.key.clone()))
            .map_err(keys::engine_error)?;
        let public = self
            .keys
            .public_key(sb, &material, None)
            .map_err(keys::engine_error)?;
        if public.der != parsed.public_key {
            self.keys.delete(sb, &material);
            return Err(bad("The private key does not match the certificate."));
        }
        let mut attributes = self.attributes(attributes, None);
        attributes["nbf"] = json!(parsed.not_before.unix_timestamp());
        attributes["exp"] = json!(parsed.not_after.unix_timestamp());
        let x5t = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, leaf);
        let mut v = json!({
            "version": version,
            "cer": STANDARD.encode(leaf),
            "x5t": keys::b64(x5t.as_ref()),
            "attributes": attributes,
        });
        if !tags.is_null() {
            v["tags"] = tags.clone();
        }

        let mut jwk = public.jwk;
        jwk["kty"] = json!(kty);
        jwk["key_ops"] = keys::default_ops(&kty);
        let mut key_version = v.clone();
        key_version["key"] = jwk;
        key_version["managed"] = json!(true);
        if let Some(o) = key_version.as_object_mut() {
            o.remove("cer");
            o.remove("x5t");
        }
        self.add_version(ctx, vault, KEYS, name, key_version)?;
        self.mark_managed(ctx, vault, KEYS, name)?;

        let content_type = policy["secret_props"]["contentType"]
            .as_str()
            .unwrap_or(PKCS12);
        let value = if content_type == PEM {
            let mut text = x509::pem("PRIVATE KEY", &issued.key);
            for der in &issued.chain {
                text.push_str(&x509::pem("CERTIFICATE", der));
            }
            text
        } else {
            STANDARD.encode(x509::pkcs12(&issued.key, &issued.chain))
        };
        self.add_secret_version(ctx, vault, name, &version, &value, content_type, &v)?;

        let stored = policy.clone();
        let record = self.upsert_certificate(ctx, vault, name, |body| {
            body["policy"] = stored;
            if let Some(versions) = body["versions"].as_array_mut() {
                versions.push(v.clone());
            }
        })?;
        Ok((record, v))
    }

    #[allow(clippy::too_many_arguments)]
    fn add_secret_version(
        &self,
        ctx: &RequestContext,
        vault: &str,
        name: &str,
        version: &str,
        value: &str,
        content_type: &str,
        certificate: &Value,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let id = Self::record_id(vault, super::SECRETS, name);
        if self.record(ctx, vault, super::SECRETS, name).is_none() {
            let t = CrudTarget {
                id: id.clone(),
                name: name.to_string(),
                parent: format!("vault:{}/secrets/", vault.to_ascii_lowercase()),
            };
            self.engine().create(
                sb,
                super::SECRET,
                &t,
                json!({"name": name, "managed": true}),
            )?;
        }
        let meta = json!({
            "attributes": certificate["attributes"],
            "contentType": content_type,
            "tags": certificate["tags"],
            "managed": true,
            "kid": format!("{name}/{version}"),
        });
        let new = NewVersion {
            id: Some(version.to_string()),
            payload: json!({ "value": value }),
            labels: Vec::new(),
            meta,
        };
        let (added, _) = self
            .versions
            .add_version(sb, &id, new, None)
            .map_err(|e| CloudError::internal(format!("{e:?}")))?;
        if certificate["attributes"]["enabled"] == false {
            self.versions
                .set_state(sb, &id, &added.id, VersionState::Disabled)
                .map_err(|e| CloudError::internal(format!("{e:?}")))?;
        }
        Ok(())
    }

    fn mark_managed(
        &self,
        ctx: &RequestContext,
        vault: &str,
        kind: super::Kind,
        name: &str,
    ) -> Result<(), CloudError> {
        if let Some(r) = self.record(ctx, vault, kind, name) {
            if r.body["managed"] != true {
                let mut body = r.body.clone();
                body["managed"] = json!(true);
                self.engine().replace(&ctx.sandbox, r, body)?;
            }
        }
        Ok(())
    }

    /// The private key a new version uses: the previous one when the policy reuses keys.
    fn new_key(&self, spec: KeySpec) -> Result<Vec<u8>, CloudError> {
        Ok(self.keys.key_pair(spec).map_err(keys::engine_error)?.0)
    }

    fn create_certificate(
        &self,
        ctx: &RequestContext,
        vault: &str,
        name: &str,
        view: &View,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        self.certificate_name_free(ctx, vault, name)?;
        let previous = self.record(ctx, vault, CERTIFICATES, name);
        let previous = previous.as_ref().map(|r| &r.body["policy"]);
        let policy = policy(&body["policy"], previous, self.now());
        if policy["key_props"]["reuse_key"] == true {
            return Err(bad(
                "Reusing a certificate's key is not supported by this emulator.",
            ));
        }
        let issuer = policy["issuer"]["name"]
            .as_str()
            .unwrap_or("Self")
            .to_string();
        if !matches!(issuer.as_str(), "Self" | "Unknown") {
            return Err(bad(format!(
                "The issuer '{issuer}' is a certificate authority, which this emulator does not run; use Self or Unknown."
            )));
        }
        let content_type = policy["secret_props"]["contentType"].as_str();
        if !matches!(content_type, Some(PKCS12 | PEM)) {
            return Err(bad("The secret content type is invalid."));
        }
        let (_, spec) = key_spec(&policy)?;
        let params = parameters(&policy, self.host.clock.now())?;
        let der = self.new_key(spec)?;
        let pair = KeyPair::try_from(der.as_slice()).map_err(crypto)?;
        let csr = params.serialize_request(&pair).map_err(crypto)?;
        let mut pending = json!({
            "issuer": {"name": issuer},
            "csr": STANDARD.encode(csr.der()),
            "status": "completed",
            "request_id": self.host.ids.hex(32),
        });
        if issuer == "Self" {
            let cert = params.self_signed(&pair).map_err(crypto)?;
            let issued = Issued {
                chain: vec![cert.der().to_vec()],
                key: der,
            };
            self.store_certificate(
                ctx,
                vault,
                name,
                &issued,
                &policy,
                &body["attributes"],
                &body["tags"],
            )?;
        } else {
            pending["status"] = json!("inProgress");
            pending["key"] = json!(STANDARD.encode(&der));
            pending["attributes"] = body["attributes"].clone();
            pending["tags"] = body["tags"].clone();
        }
        let stored = pending.clone();
        let policy = policy.clone();
        self.upsert_certificate(ctx, vault, name, |b| {
            b["pending"] = stored;
            b["policy"] = policy;
        })?;
        // Key Vault accepts the request before it has the certificate, and SDK pollers rely on it.
        let mut accepted = pending;
        accepted["status"] = json!("inProgress");
        Ok(OpOutput::json_status(
            202,
            Self::operation(view, name, &accepted),
        ))
    }

    fn import_certificate(
        &self,
        ctx: &RequestContext,
        vault: &str,
        name: &str,
        view: &View,
        body: &Value,
    ) -> Result<Value, CloudError> {
        self.certificate_name_free(ctx, vault, name)?;
        let value = body["value"]
            .as_str()
            .ok_or_else(|| bad("The parameter 'value' is required."))?;
        let unsupported = || {
            bad("MCLE imports PEM files with a PKCS#8 key, or PKCS#12 files that are not encrypted.")
        };
        // The value is PEM text, or the base64 of a PEM or PKCS#12 file.
        let bytes = STANDARD.decode(value.trim()).ok();
        let text = match &bytes {
            Some(b) => std::str::from_utf8(b).ok(),
            None => Some(value),
        };
        let pem = text.filter(|t| t.contains("-----BEGIN"));
        let (issued, content_type) = if let Some(text) = pem {
            let blocks = x509::pem_blocks(text);
            let key = blocks
                .iter()
                .find(|b| b.0 == "PRIVATE KEY")
                .ok_or_else(unsupported)?
                .1
                .clone();
            let chain = blocks
                .into_iter()
                .filter(|b| b.0 == "CERTIFICATE")
                .map(|b| b.1)
                .collect();
            (Issued { chain, key }, PEM)
        } else {
            let der = bytes.ok_or_else(unsupported)?;
            let (key, chain) = x509::read_pkcs12(&der).ok_or_else(unsupported)?;
            (Issued { chain, key }, PKCS12)
        };
        let leaf = issued.chain.first().ok_or_else(unsupported)?;
        let parsed = x509::certificate(leaf).ok_or_else(|| bad("The certificate is invalid."))?;
        let mut given = body["policy"].clone();
        if !given.is_object() {
            given = json!({});
        }
        if given["secret_props"]["contentType"].is_null() {
            given["secret_props"] = json!({ "contentType": content_type });
        }
        let mut policy = policy(&given, None, self.now());
        policy["x509_props"]["subject"] = json!(parsed.subject);
        policy["issuer"] = json!({"name": "Unknown"});
        let (kty, size) = self.imported_key_type(ctx, &issued.key)?;
        policy["key_props"]["kty"] = json!(kty);
        match size {
            Ok(bits) => policy["key_props"]["key_size"] = json!(bits),
            Err(curve) => {
                policy["key_props"]["crv"] = json!(curve);
                if let Some(o) = policy["key_props"].as_object_mut() {
                    o.remove("key_size");
                }
            }
        }
        let (record, v) = self.store_certificate(
            ctx,
            vault,
            name,
            &issued,
            &policy,
            &body["attributes"],
            &body["tags"],
        )?;
        Ok(Self::bundle(view, name, &record, &v))
    }

    /// Key type and size (or curve) of a PKCS#8 private key.
    fn imported_key_type(
        &self,
        ctx: &RequestContext,
        key: &[u8],
    ) -> Result<(&'static str, Result<u32, &'static str>), CloudError> {
        let probe = format!("azure/probe/{}", self.host.ids.hex(32));
        for (spec, kty, size) in [
            (KeySpec::Rsa(2048), "RSA", Ok(2048)),
            (KeySpec::Rsa(3072), "RSA", Ok(3072)),
            (KeySpec::Rsa(4096), "RSA", Ok(4096)),
            (KeySpec::EcP256, "EC", Err("P-256")),
            (KeySpec::EcP384, "EC", Err("P-384")),
        ] {
            if self
                .keys
                .create(&ctx.sandbox, &probe, spec, Some(key.to_vec()))
                .is_ok()
            {
                self.keys.delete(&ctx.sandbox, &probe);
                return Ok((kty, size));
            }
        }
        Err(bad("The private key is not an RSA or P-256 or P-384 key."))
    }

    fn merge_certificate(
        &self,
        ctx: &RequestContext,
        vault: &str,
        name: &str,
        view: &View,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let r = self.live(ctx, vault, CERTIFICATES, name)?;
        let pending = r.body["pending"].clone();
        if pending["status"] != "inProgress" {
            return Err(pending_not_found(name));
        }
        let chain: Option<Vec<Vec<u8>>> =
            body["x5c"].as_array().filter(|a| !a.is_empty()).map(|a| {
                a.iter()
                    .filter_map(|c| {
                        let text = c.as_str()?;
                        let bytes = STANDARD.decode(text.trim()).ok()?;
                        // Each entry is DER, or the bytes of a PEM file.
                        match std::str::from_utf8(&bytes) {
                            Ok(p) if p.contains("-----BEGIN") => {
                                x509::pem_blocks(p).into_iter().next().map(|b| b.1)
                            }
                            _ => Some(bytes),
                        }
                    })
                    .collect()
            });
        let chain = chain.ok_or_else(|| bad("The parameter 'x5c' is required."))?;
        let key = STANDARD
            .decode(pending["key"].as_str().unwrap_or_default())
            .map_err(|_| CloudError::internal("corrupt pending certificate"))?;
        let or = |given: &Value, stored: &Value| {
            if given.is_null() {
                stored.clone()
            } else {
                given.clone()
            }
        };
        let (record, v) = self.store_certificate(
            ctx,
            vault,
            name,
            &Issued { chain, key },
            &r.body["policy"],
            &or(&body["attributes"], &pending["attributes"]),
            &or(&body["tags"], &pending["tags"]),
        )?;
        let out = Self::bundle(view, name, &record, &v);
        self.upsert_certificate(ctx, vault, name, |b| {
            if let Some(o) = b.as_object_mut() {
                o.remove("pending");
            }
        })?;
        Ok(OpOutput::json_status(201, out))
    }

    fn issuer_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        vault: &str,
        view: &View,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.engine();
        let sb = &ctx.sandbox;
        let parent = format!("vault:{}/certificates/issuers/", vault.to_ascii_lowercase());
        let name = input.param("issuer-name").unwrap_or_default().to_string();
        let id = format!("{parent}{}", name.to_ascii_lowercase());
        let render = |r: &CrudRecord| {
            let mut out = r.body.clone();
            let name = out["name"].as_str().unwrap_or_default().to_string();
            if let Some(o) = out.as_object_mut() {
                o.remove("name");
            }
            if let Some(c) = out["credentials"].as_object_mut() {
                c.remove("pwd");
            }
            out["id"] = json!(format!("{}/certificates/issuers/{name}", view.base));
            out
        };
        if op == "GetCertificateIssuers" {
            let value: Vec<Value> = engine
                .list(sb, ISSUER, &parent)
                .iter()
                .map(|r| {
                    let full = render(r);
                    json!({"id": full["id"], "provider": full["provider"]})
                })
                .collect();
            return Ok(OpOutput::json(json!({"value": value, "nextLink": null})));
        }
        let missing = || {
            CloudError::not_found(format!("Certificate issuer not found: {name}"))
                .with_code("CertificateIssuerNotFound")
        };
        let current = engine.get(sb, ISSUER, &id);
        match op {
            "GetCertificateIssuer" => current
                .map(|r| OpOutput::json(render(&r)))
                .ok_or_else(missing),
            "DeleteCertificateIssuer" => {
                let r = current.ok_or_else(missing)?;
                engine.delete(sb, ISSUER, &id);
                Ok(OpOutput::json(render(&r)))
            }
            _ => {
                let mut body = match (&current, op) {
                    (Some(r), "UpdateCertificateIssuer") => r.body.clone(),
                    (None, "UpdateCertificateIssuer") => return Err(missing()),
                    _ => {
                        json!({"name": name, "attributes": {"enabled": true, "created": self.now()}})
                    }
                };
                if op == "SetCertificateIssuer" && input.body["provider"].as_str().is_none() {
                    return Err(bad("The parameter 'provider' is required."));
                }
                for k in ["provider", "credentials", "org_details", "attributes"] {
                    if let Some(fields) = input.body[k].as_object() {
                        let mut merged = body[k].as_object().cloned().unwrap_or_else(Map::new);
                        merged.extend(fields.clone());
                        body[k] = Value::Object(merged);
                    } else if !input.body[k].is_null() {
                        body[k] = input.body[k].clone();
                    }
                }
                body["attributes"]["updated"] = json!(self.now());
                let r = match current {
                    Some(r) => engine.replace(sb, r, body)?,
                    None => {
                        let t = CrudTarget {
                            id,
                            name: name.clone(),
                            parent,
                        };
                        engine
                            .create(sb, ISSUER, &t, body)?
                            .ok_or_else(|| CloudError::conflict("The issuer already exists."))?
                    }
                };
                Ok(OpOutput::json(render(&r)))
            }
        }
    }

    /// Deletes, recovers or purges the key and secret that go with a certificate.
    fn cascade(
        &self,
        ctx: &RequestContext,
        vault: &str,
        name: &str,
        action: &str,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let engine = self.engine();
        let secret = Self::record_id(vault, super::SECRETS, name);
        let failed = |e: mcle_engine_secrets::SecretsError| CloudError::internal(format!("{e:?}"));
        if self.record(ctx, vault, super::SECRETS, name).is_some() {
            match action {
                "delete" => {
                    self.versions
                        .schedule_deletion(sb, &secret, Duration::days(RETENTION_DAYS))
                        .map_err(failed)?;
                }
                "recover" => {
                    self.versions.restore(sb, &secret).map_err(failed)?;
                }
                _ => {
                    engine.delete(sb, super::SECRET, &secret);
                    self.versions.purge(sb, &secret);
                }
            }
        }
        if let Some(r) = self.record(ctx, vault, KEYS, name) {
            match action {
                "purge" => self.purge_key(ctx, vault, name, &r),
                _ => {
                    let mut body = r.body.clone();
                    if action == "delete" {
                        let now = self.now();
                        body["deleted"] = json!({"deletedDate": now,
                            "scheduledPurgeDate": now + RETENTION_DAYS * 86_400});
                    } else if let Some(o) = body.as_object_mut() {
                        o.remove("deleted");
                    }
                    engine.replace(sb, r, body)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn certificate_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        vault: &str,
        view: &View,
    ) -> Result<OpOutput, CloudError> {
        if op.contains("Issuer") {
            return self.issuer_op(ctx, op, vault, view, input);
        }
        let engine = self.engine();
        let sb = &ctx.sandbox;
        let b = &input.body;
        let name = input
            .param("certificate-name")
            .unwrap_or_default()
            .to_string();
        let wanted = input.param("certificate-version");
        let missing = || Self::not_found(CERTIFICATES, &name, vault);
        // A certificate awaiting its merge has a record but no version.
        let issued = |r: &CrudRecord| Self::version(r, None).is_some();
        let listed = |deleted: bool| {
            engine
                .list(
                    sb,
                    CERTIFICATE,
                    &format!("vault:{}/certificates/", vault.to_ascii_lowercase()),
                )
                .into_iter()
                .filter(move |r| !r.body["deleted"].is_null() == deleted)
        };
        let out = match op {
            "CreateCertificate" => return self.create_certificate(ctx, vault, &name, view, b),
            "ImportCertificate" => self.import_certificate(ctx, vault, &name, view, b)?,
            "MergeCertificate" => return self.merge_certificate(ctx, vault, &name, view, b),
            "GetCertificate" | "GetCurrentCertificate" => {
                let r = self.live(ctx, vault, CERTIFICATES, &name)?;
                let v = Self::version(&r, wanted).ok_or_else(missing)?;
                Self::bundle(view, &name, &r, v)
            }
            "UpdateCertificate" | "UpdateCurrentCertificate" => {
                let r = self.live(ctx, vault, CERTIFICATES, &name)?;
                let mut v = Self::version(&r, wanted).ok_or_else(missing)?.clone();
                v["attributes"] = self.attributes(&b["attributes"], Some(&v["attributes"]));
                if !b["tags"].is_null() {
                    v["tags"] = b["tags"].clone();
                }
                let given = &b["policy"];
                let now = self.now();
                let changed = v.clone();
                let record = self.upsert_certificate(ctx, vault, &name, |body| {
                    if given.is_object() {
                        body["policy"] = policy(given, Some(&body["policy"]), now);
                    }
                    for x in body["versions"].as_array_mut().into_iter().flatten() {
                        if x["version"] == changed["version"] {
                            *x = changed.clone();
                        }
                    }
                })?;
                Self::bundle(view, &name, &record, &v)
            }
            "GetCertificates" => {
                let value: Vec<Value> = listed(false)
                    .filter(issued)
                    .filter_map(|r| {
                        let n = r.body["name"].as_str()?;
                        Some(Self::certificate_item(
                            view,
                            n,
                            Self::version(&r, None)?,
                            false,
                        ))
                    })
                    .collect();
                json!({"value": value, "nextLink": null})
            }
            "GetCertificateVersions" => {
                let r = self.live(ctx, vault, CERTIFICATES, &name)?;
                let value: Vec<Value> = r.body["versions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| Self::certificate_item(view, &name, v, true))
                    .collect();
                json!({"value": value, "nextLink": null})
            }
            "GetCertificatePolicy" => {
                let r = self.live(ctx, vault, CERTIFICATES, &name)?;
                Self::render_policy(view.base, &name, &r.body["policy"])
            }
            "UpdateCertificatePolicy" => {
                let r = self.live(ctx, vault, CERTIFICATES, &name)?;
                let policy = policy(b, Some(&r.body["policy"]), self.now());
                let mut body = r.body.clone();
                body["policy"] = policy.clone();
                engine.replace(sb, r, body)?;
                Self::render_policy(view.base, &name, &policy)
            }
            "GetCertificateOperation"
            | "UpdateCertificateOperation"
            | "DeleteCertificateOperation" => {
                let r = self.live(ctx, vault, CERTIFICATES, &name)?;
                let mut pending = r.body["pending"].clone();
                if pending.is_null() {
                    return Err(pending_not_found(&name));
                }
                if op == "UpdateCertificateOperation" {
                    if b["cancellation_requested"] != true {
                        return Err(bad("Only cancellation can be requested."));
                    }
                    if pending["status"] == "inProgress" {
                        pending["status"] = json!("cancelled");
                        pending["cancelled"] = json!(true);
                    }
                }
                let out = Self::operation(view, &name, &pending);
                if op != "GetCertificateOperation" {
                    let delete = op == "DeleteCertificateOperation";
                    self.upsert_certificate(ctx, vault, &name, |body| {
                        if delete {
                            if let Some(o) = body.as_object_mut() {
                                o.remove("pending");
                            }
                        } else {
                            body["pending"] = pending.clone();
                        }
                    })?;
                }
                out
            }
            "DeleteCertificate" => {
                let r = self.live(ctx, vault, CERTIFICATES, &name)?;
                let now = self.now();
                let deleted = json!({"deletedDate": now, "scheduledPurgeDate": now + RETENTION_DAYS * 86_400});
                let mut body = r.body.clone();
                body["deleted"] = deleted.clone();
                let r = engine.replace(sb, r, body)?;
                self.cascade(ctx, vault, &name, "delete")?;
                let v = Self::version(&r, None).cloned().unwrap_or_default();
                let out = Self::bundle(view, &name, &r, &v);
                view.with_deletion(CERTIFICATES, &name, out, &deleted)
            }
            "GetDeletedCertificate" => {
                let r = self.deleted(ctx, vault, CERTIFICATES, &name)?;
                let v = Self::version(&r, None).cloned().unwrap_or_default();
                let out = Self::bundle(view, &name, &r, &v);
                view.with_deletion(CERTIFICATES, &name, out, &r.body["deleted"])
            }
            "GetDeletedCertificates" => {
                let value: Vec<Value> = listed(true)
                    .filter_map(|r| {
                        let n = r.body["name"].as_str()?;
                        let v = Self::version(&r, None).cloned().unwrap_or_default();
                        let item = Self::certificate_item(view, n, &v, false);
                        Some(view.with_deletion(CERTIFICATES, n, item, &r.body["deleted"]))
                    })
                    .collect();
                json!({"value": value, "nextLink": null})
            }
            "PurgeDeletedCertificate" => {
                let r = self.deleted(ctx, vault, CERTIFICATES, &name)?;
                engine.delete(sb, CERTIFICATE, &r.id);
                self.cascade(ctx, vault, &name, "purge")?;
                return Ok(OpOutput::empty(204));
            }
            "RecoverDeletedCertificate" => {
                let r = self.deleted(ctx, vault, CERTIFICATES, &name)?;
                let mut body = r.body.clone();
                body.as_object_mut().map(|o| o.remove("deleted"));
                let r = engine.replace(sb, r, body)?;
                self.cascade(ctx, vault, &name, "recover")?;
                let v = Self::version(&r, None).cloned().unwrap_or_default();
                Self::bundle(view, &name, &r, &v)
            }
            _ => return Err(CloudError::not_implemented("keyvaultdata", op)),
        };
        Ok(OpOutput::json(out))
    }
}
