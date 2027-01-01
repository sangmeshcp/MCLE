//! SAML providers, server and signing certificates, SSH public keys and virtual MFA devices.

use crate::more::{array, conflict, exists, page, stamp, view};
use crate::pem::{self, RsaKey};
use crate::{account, no_such_entity, required, Iam};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use mcle_cloud_aws::{keys, mfa};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudRecord, OpInput, RequestContext, Store};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MAX_SIGNING_CERTIFICATES: usize = 2;
const MAX_SSH_KEYS: usize = 5;
const MAX_SERVER_CERTIFICATES: usize = 20;
const MAX_SAML_PROVIDERS: usize = 100;
const MAX_MFA_PER_USER: usize = 8;
const UPPER: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn invalid(code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into()).with_code(code)
}

fn limit(what: &str, max: usize) -> CloudError {
    conflict(
        "LimitExceeded",
        format!("Cannot exceed quota for {what}: {max}"),
    )
}

fn status(input: &OpInput) -> Result<&str, CloudError> {
    let s = required(input, "Status")?;
    if matches!(s, "Active" | "Inactive") {
        Ok(s)
    } else {
        Err(invalid("ValidationError", format!("1 validation error detected: Value '{s}' at 'status' failed to satisfy constraint: Member must satisfy enum value set: [Active, Inactive]")))
    }
}

/// Sets the tags a `Tag…` call adds and drops those an `Untag…` call names.
fn retag(body: &mut Value, input: &OpInput) -> Result<(), CloudError> {
    let mut tags = array(&body["Tags"]);
    let gone = array(&input.body["TagKeys"]);
    tags.retain(|t| !gone.contains(&t["Key"]));
    for t in array(&input.body["Tags"]) {
        match tags.iter_mut().find(|x| x["Key"] == t["Key"]) {
            Some(old) => *old = t,
            None => tags.push(t),
        }
    }
    if tags.len() > 50 {
        return Err(conflict(
            "LimitExceeded",
            "The number of tags has reached the maximum limit.",
        ));
    }
    body["Tags"] = Value::Array(tags);
    Ok(())
}

/// The `validUntil` of SAML metadata, or a hundred years on, as AWS does without one.
fn valid_until(metadata: &str, now: OffsetDateTime) -> String {
    let given = metadata
        .split_once("validUntil=\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .and_then(|(v, _)| OffsetDateTime::parse(v, &Rfc3339).ok());
    stamp(given.unwrap_or(now + time::Duration::days(36_525)))
}

fn saml_metadata(input: &OpInput) -> Result<&str, CloudError> {
    let doc = required(input, "SAMLMetadataDocument")?;
    if !(1000..=10_000_000).contains(&doc.len()) || !doc.contains("EntityDescriptor") {
        return Err(invalid("InvalidInput", "Could not parse metadata."));
    }
    Ok(doc)
}

impl Iam {
    fn items(&self, ns: &'static str) -> Store<Value> {
        Store::new(self.host.state.clone(), ns)
    }

    fn listed(&self, ctx: &RequestContext, ns: &'static str) -> Vec<Value> {
        self.items(ns)
            .list(&ctx.sandbox, &format!("{}/", account(ctx)))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn server_certificate(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.items("aws-iam-server-cert")
            .get(&ctx.sandbox, &format!("{}/{name}", account(ctx)))
            .ok_or_else(|| {
                no_such_entity(format!(
                    "The Server Certificate with name {name} cannot be found."
                ))
            })
    }

    fn saml_provider(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let arn = required(input, "SAMLProviderArn")?;
        arn.split_once(":saml-provider/")
            .and_then(|(_, name)| {
                self.items("aws-iam-saml")
                    .get(&ctx.sandbox, &format!("{}/{name}", account(ctx)))
            })
            .filter(|p| p["Arn"] == arn)
            .ok_or_else(|| no_such_entity(format!("Manifest not found for arn {arn}")))
    }

    /// The user an operation names, or else the calling one.
    pub(crate) fn user_of(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<CrudRecord, CloudError> {
        let name = match input.body_str("UserName") {
            Some(n) => n,
            None => ctx
                .principal
                .id
                .split_once(":user/")
                .and_then(|(_, path)| path.rsplit('/').next())
                .ok_or_else(|| {
                    invalid(
                        "ValidationError",
                        "Must specify userName when calling with non-User credentials",
                    )
                })?,
        };
        self.load(ctx, "user", name)
    }

    /// The user's SSH keys or signing certificates, kept in its record.
    fn held(
        user: &CrudRecord,
        member: &str,
        input: &OpInput,
        id_field: &str,
    ) -> Result<(Vec<Value>, usize), CloudError> {
        let id = required(input, id_field)?;
        let all = array(&user.body[member]);
        let at = all
            .iter()
            .position(|k| k[id_field] == id)
            .ok_or_else(|| no_such_entity(format!("The {id_field} {id} cannot be found.")))?;
        Ok((all, at))
    }

    fn device(&self, ctx: &RequestContext, serial: &str) -> Result<mfa::Device, CloudError> {
        mfa::get(&self.host, &ctx.sandbox, &account(ctx), serial).ok_or_else(|| {
            no_such_entity(format!(
                "MFA Device with serial number {serial} does not exist."
            ))
        })
    }

    fn devices(&self, ctx: &RequestContext) -> Vec<mfa::Device> {
        mfa::list(&self.host, &ctx.sandbox, &account(ctx))
    }

    fn user_by_id(&self, ctx: &RequestContext, id: &str) -> Option<CrudRecord> {
        self.all(ctx, "user")
            .into_iter()
            .find(|u| u.body["UserId"] == id)
    }

    /// The device assigned to `user`, named by the request.
    fn own_device(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        user: &CrudRecord,
    ) -> Result<mfa::Device, CloudError> {
        let d = self.device(ctx, required(input, "SerialNumber")?)?;
        if d.user_id.as_deref() != user.body["UserId"].as_str() {
            return Err(no_such_entity(format!(
                "MFA Device with serial number {} is not assigned to user {}.",
                d.serial, user.name
            )));
        }
        Ok(d)
    }

    /// The drift at which the two codes of the request are consecutive.
    fn codes(&self, input: &OpInput, d: &mfa::Device, window: i64) -> Result<i64, CloudError> {
        let first = required(input, "AuthenticationCode1")?;
        let second = required(input, "AuthenticationCode2")?;
        mfa::pair(
            d,
            first,
            second,
            self.host.clock.now().unix_timestamp(),
            window,
        )
        .ok_or_else(|| {
            CloudError::new(
                ErrorKind::AccessDenied,
                "Authentication code for device is not valid.",
            )
            .with_code("InvalidAuthenticationCode")
        })
    }

    /// Why IAM would refuse to delete `user`.
    pub fn user_deletable(&self, ctx: &RequestContext, name: &str) -> Result<(), CloudError> {
        let Ok(user) = self.load(ctx, "user", name) else {
            return Ok(());
        };
        let b = &user.body;
        let why = if !array(&b["_groups"]).is_empty() {
            "remove the user from its groups first"
        } else if !array(&b["_attached"]).is_empty() {
            "detach all policies first"
        } else if b["_inline"].as_object().is_some_and(|m| !m.is_empty()) {
            "delete policies first"
        } else if !b["_login"].is_null() {
            "delete login profile first"
        } else if !keys::for_user(&self.host, &account(ctx), name).is_empty() {
            "delete access keys first"
        } else if !array(&b["_ssh"]).is_empty() {
            "delete SSH public keys first"
        } else if !array(&b["_signing"]).is_empty() {
            "delete signing certificates first"
        } else if !array(&b["_service"]).is_empty() {
            "delete service-specific credentials first"
        } else if self
            .devices(ctx)
            .iter()
            .any(|d| d.user_id.as_deref() == b["UserId"].as_str())
        {
            "deactivate MFA devices first"
        } else {
            return Ok(());
        };
        Err(conflict(
            "DeleteConflict",
            format!("Cannot delete entity, must {why}."),
        ))
    }

    pub fn credentials(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        if op.contains("SAML") {
            self.saml(ctx, op, input)
        } else if op.contains("ServerCertificate") {
            self.server_certificates(ctx, op, input)
        } else if op.contains("MFA") {
            self.mfa_devices(ctx, op, input)
        } else {
            self.user_keys(ctx, op, input)
        }
    }

    fn saml(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let store = self.items("aws-iam-saml");
        let key = |p: &Value| {
            format!(
                "{}/{}",
                account(ctx),
                p["Name"].as_str().unwrap_or_default()
            )
        };
        let now = self.host.clock.now();
        Ok(match op {
            "CreateSAMLProvider" => {
                let name = required(input, "Name")?;
                let doc = saml_metadata(input)?;
                if self.listed(ctx, "aws-iam-saml").len() >= MAX_SAML_PROVIDERS {
                    return Err(limit("SAMLProvidersPerAccount", MAX_SAML_PROVIDERS));
                }
                let mut p = json!({
                    "Name": name,
                    "Arn": format!("arn:aws:iam::{}:saml-provider/{name}", account(ctx)),
                    "SAMLProviderUUID": self.host.ids.uuid(),
                    "SAMLMetadataDocument": doc,
                    "CreateDate": stamp(now),
                    "ValidUntil": valid_until(doc, now),
                });
                retag(&mut p, input)?;
                if !store.insert_new(&ctx.sandbox, &key(&p), &p)? {
                    return Err(exists(format!("SAMLProvider {name} already exists.")));
                }
                json!({"SAMLProviderArn": p["Arn"], "Tags": p["Tags"]})
            }
            "GetSAMLProvider" => {
                let mut p = self.saml_provider(ctx, input)?;
                if let Some(o) = p.as_object_mut() {
                    o.remove("Name");
                    o.remove("Arn");
                }
                p
            }
            "ListSAMLProviders" => {
                let list: Vec<Value> = self
                    .listed(ctx, "aws-iam-saml")
                    .iter()
                    .map(|p| json!({"Arn": p["Arn"], "ValidUntil": p["ValidUntil"], "CreateDate": p["CreateDate"]}))
                    .collect();
                json!({ "SAMLProviderList": list })
            }
            "UpdateSAMLProvider" => {
                let mut p = self.saml_provider(ctx, input)?;
                if input.body_str("SAMLMetadataDocument").is_some() {
                    let doc = saml_metadata(input)?;
                    p["SAMLMetadataDocument"] = json!(doc);
                    p["ValidUntil"] = json!(valid_until(doc, now));
                }
                store.put(&ctx.sandbox, &key(&p), &p)?;
                json!({"SAMLProviderArn": p["Arn"]})
            }
            "DeleteSAMLProvider" => {
                let p = self.saml_provider(ctx, input)?;
                store.delete(&ctx.sandbox, &key(&p));
                json!({})
            }
            "TagSAMLProvider" | "UntagSAMLProvider" => {
                let mut p = self.saml_provider(ctx, input)?;
                retag(&mut p, input)?;
                store.put(&ctx.sandbox, &key(&p), &p)?;
                json!({})
            }
            "ListSAMLProviderTags" => page(
                input,
                "Tags",
                array(&self.saml_provider(ctx, input)?["Tags"]),
            ),
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }

    fn server_certificates(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let store = self.items("aws-iam-server-cert");
        let account = account(ctx);
        let key = |name: &str| format!("{account}/{name}");
        let arn = |path: &str, name: &str| {
            format!("arn:aws:iam::{account}:server-certificate{path}{name}")
        };
        let taken = |name: &str| {
            exists(format!(
                "The Server Certificate with name {name} already exists."
            ))
        };
        Ok(match op {
            "UploadServerCertificate" => {
                let name = required(input, "ServerCertificateName")?;
                let body = required(input, "CertificateBody")?;
                let malformed = || invalid("MalformedCertificate", "Unable to parse certificate.");
                let expires = pem::certificate_expiry(body).ok_or_else(malformed)?;
                // The private key is checked for its form and then dropped: nothing returns it.
                if !pem::is_private_key(required(input, "PrivateKey")?) {
                    return Err(invalid("MalformedCertificate", "Unable to parse key."));
                }
                let chain = input.body_str("CertificateChain");
                if chain.is_some_and(|c| pem::certificate_expiry(c).is_none()) {
                    return Err(invalid(
                        "MalformedCertificate",
                        "Unable to parse certificate chain.",
                    ));
                }
                if self.listed(ctx, "aws-iam-server-cert").len() >= MAX_SERVER_CERTIFICATES {
                    return Err(limit(
                        "ServerCertificatesPerAccount",
                        MAX_SERVER_CERTIFICATES,
                    ));
                }
                let path = input.body_str("Path").unwrap_or("/");
                let mut cert = json!({
                    "Metadata": {
                        "Path": path,
                        "ServerCertificateName": name,
                        "ServerCertificateId": format!("ASCA{}", self.host.ids.pick_alphabet(17, UPPER)),
                        "Arn": arn(path, name),
                        "UploadDate": stamp(self.host.clock.now()),
                        "Expiration": stamp(expires),
                    },
                    // Without the space around it, which the Terraform provider expects.
                    "CertificateBody": body.trim(),
                });
                if let Some(chain) = chain {
                    cert["CertificateChain"] = json!(chain.trim());
                }
                retag(&mut cert, input)?;
                if !store.insert_new(&ctx.sandbox, &key(name), &cert)? {
                    return Err(taken(name));
                }
                json!({"ServerCertificateMetadata": cert["Metadata"], "Tags": cert["Tags"]})
            }
            "GetServerCertificate" => {
                let cert =
                    self.server_certificate(ctx, required(input, "ServerCertificateName")?)?;
                let mut out = cert.clone();
                if let Some(o) = out.as_object_mut() {
                    o.remove("Metadata");
                }
                out["ServerCertificateMetadata"] = cert["Metadata"].clone();
                json!({ "ServerCertificate": out })
            }
            "ListServerCertificates" => {
                let prefix = input.body_str("PathPrefix").unwrap_or("/");
                let list = self
                    .listed(ctx, "aws-iam-server-cert")
                    .iter()
                    .map(|c| c["Metadata"].clone())
                    .filter(|m| m["Path"].as_str().unwrap_or("/").starts_with(prefix))
                    .collect();
                page(input, "ServerCertificateMetadataList", list)
            }
            "DeleteServerCertificate" => {
                let name = required(input, "ServerCertificateName")?;
                self.server_certificate(ctx, name)?;
                store.delete(&ctx.sandbox, &key(name));
                json!({})
            }
            "UpdateServerCertificate" => {
                let old = required(input, "ServerCertificateName")?;
                let mut cert = self.server_certificate(ctx, old)?;
                let name = input.body_str("NewServerCertificateName").unwrap_or(old);
                if name != old && self.server_certificate(ctx, name).is_ok() {
                    return Err(taken(name));
                }
                let path = input
                    .body_str("NewPath")
                    .or(cert["Metadata"]["Path"].as_str())
                    .unwrap_or("/")
                    .to_string();
                cert["Metadata"]["ServerCertificateName"] = json!(name);
                cert["Metadata"]["Arn"] = json!(arn(&path, name));
                cert["Metadata"]["Path"] = json!(path);
                store.delete(&ctx.sandbox, &key(old));
                store.put(&ctx.sandbox, &key(name), &cert)?;
                json!({})
            }
            "TagServerCertificate" | "UntagServerCertificate" => {
                let name = required(input, "ServerCertificateName")?;
                let mut cert = self.server_certificate(ctx, name)?;
                retag(&mut cert, input)?;
                store.put(&ctx.sandbox, &key(name), &cert)?;
                json!({})
            }
            "ListServerCertificateTags" => {
                let cert =
                    self.server_certificate(ctx, required(input, "ServerCertificateName")?)?;
                page(input, "Tags", array(&cert["Tags"]))
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }

    fn user_keys(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let user = self.user_of(ctx, input)?;
        let mut body = user.body.clone();
        let now = stamp(self.host.clock.now());
        let (member, id_field) = if op.contains("SSH") {
            ("_ssh", "SSHPublicKeyId")
        } else {
            ("_signing", "CertificateId")
        };
        let mut all = array(&body[member]);
        let out = match op {
            "UploadSSHPublicKey" => {
                let text = required(input, "SSHPublicKeyBody")?.trim();
                let encoding = if text.starts_with("-----BEGIN") {
                    "PEM"
                } else {
                    "SSH"
                };
                let key = match encoding {
                    "PEM" => RsaKey::from_pem(text),
                    _ => RsaKey::from_ssh(text),
                }
                .ok_or_else(|| {
                    invalid(
                        "UnrecognizedPublicKeyEncoding",
                        "The public key encoding format is unsupported or unrecognized.",
                    )
                })?;
                if key.bits() < 2048 {
                    return Err(invalid(
                        "InvalidPublicKey",
                        "The public key must be an RSA key of at least 2048 bits.",
                    ));
                }
                let fingerprint = key.fingerprint();
                if all.iter().any(|k| k["Fingerprint"] == fingerprint.as_str()) {
                    return Err(invalid(
                        "DuplicateSSHPublicKey",
                        "The SSH public key is already associated with the specified IAM user.",
                    ));
                }
                if all.len() >= MAX_SSH_KEYS {
                    return Err(limit("SSHPublicKeysPerUser", MAX_SSH_KEYS));
                }
                let entry = json!({
                    "SSHPublicKeyId": format!("APKA{}", self.host.ids.pick_alphabet(17, UPPER)),
                    "Fingerprint": fingerprint,
                    "SSHPublicKeyBody": text,
                    "Encoding": encoding,
                    "Status": "Active",
                    "UploadDate": now,
                });
                all.push(entry.clone());
                let mut shown = entry;
                shown["UserName"] = json!(user.name);
                if let Some(o) = shown.as_object_mut() {
                    o.remove("Encoding");
                }
                json!({ "SSHPublicKey": shown })
            }
            "GetSSHPublicKey" => {
                let (all, at) = Self::held(&user, member, input, id_field)?;
                let mut shown = all[at].clone();
                let stored = shown["SSHPublicKeyBody"].as_str().unwrap_or_default();
                let wanted = required(input, "Encoding")?;
                let converted = match wanted {
                    e if shown["Encoding"] == e => Some(stored.to_string()),
                    "SSH" => RsaKey::from_pem(stored).map(|k| k.ssh()),
                    "PEM" => RsaKey::from_ssh(stored).map(|k| k.pem()),
                    _ => None,
                }
                .ok_or_else(|| {
                    invalid(
                        "UnrecognizedPublicKeyEncoding",
                        "The public key encoding format is unsupported or unrecognized.",
                    )
                })?;
                shown["SSHPublicKeyBody"] = json!(converted);
                shown["UserName"] = json!(user.name);
                if let Some(o) = shown.as_object_mut() {
                    o.remove("Encoding");
                }
                return Ok(json!({ "SSHPublicKey": shown }));
            }
            "ListSSHPublicKeys" | "ListSigningCertificates" => {
                let fields: &[&str] = if member == "_ssh" {
                    &["SSHPublicKeyId", "Status", "UploadDate"]
                } else {
                    &["CertificateId", "CertificateBody", "Status", "UploadDate"]
                };
                let items = all
                    .iter()
                    .map(|k| {
                        let mut v = json!({"UserName": user.name});
                        for f in fields {
                            v[*f] = k[*f].clone();
                        }
                        v
                    })
                    .collect();
                let name = if member == "_ssh" {
                    "SSHPublicKeys"
                } else {
                    "Certificates"
                };
                return Ok(page(input, name, items));
            }
            "UploadSigningCertificate" => {
                let cert = required(input, "CertificateBody")?;
                if pem::certificate_expiry(cert).is_none() {
                    return Err(invalid(
                        "MalformedCertificate",
                        "Unable to parse certificate.",
                    ));
                }
                let der = pem::block(cert).map(|(_, der)| STANDARD.encode(der));
                if all.iter().any(|c| {
                    pem::block(c["CertificateBody"].as_str().unwrap_or_default())
                        .map(|(_, der)| STANDARD.encode(der))
                        == der
                }) {
                    return Err(conflict(
                        "DuplicateCertificate",
                        "The same certificate has already been uploaded for this user.",
                    ));
                }
                if all.len() >= MAX_SIGNING_CERTIFICATES {
                    return Err(limit(
                        "SigningCertificatesPerUser",
                        MAX_SIGNING_CERTIFICATES,
                    ));
                }
                let entry = json!({
                    "CertificateId": self.host.ids.pick_alphabet(32, UPPER),
                    "CertificateBody": cert,
                    "Status": "Active",
                    "UploadDate": now,
                });
                all.push(entry.clone());
                let mut shown = entry;
                shown["UserName"] = json!(user.name);
                json!({ "Certificate": shown })
            }
            "UpdateSSHPublicKey" | "UpdateSigningCertificate" => {
                let status = status(input)?;
                let (held, at) = Self::held(&user, member, input, id_field)?;
                all = held;
                all[at]["Status"] = json!(status);
                json!({})
            }
            "DeleteSSHPublicKey" | "DeleteSigningCertificate" => {
                let (held, at) = Self::held(&user, member, input, id_field)?;
                all = held;
                all.remove(at);
                json!({})
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        };
        body[member] = Value::Array(all);
        self.save(ctx, user, body)?;
        Ok(out)
    }

    fn mfa_devices(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let account = account(ctx);
        let listed = |u: &CrudRecord, d: &mfa::Device| json!({"UserName": u.name, "SerialNumber": d.serial, "EnableDate": d.enable_date});
        Ok(match op {
            "CreateVirtualMFADevice" => {
                let name = required(input, "VirtualMFADeviceName")?;
                let path = input.body_str("Path").unwrap_or("/");
                let serial = format!("arn:aws:iam::{account}:mfa{path}{name}");
                if self.device(ctx, &serial).is_ok() {
                    return Err(exists(format!(
                        "MFADevice entity at path {path} and name {name} already exists."
                    )));
                }
                let mut tags = json!({});
                retag(&mut tags, input)?;
                let device = mfa::Device {
                    serial: serial.clone(),
                    path: path.to_string(),
                    seed: (0..20).map(|_| self.host.ids.next_u64() as u8).collect(),
                    tags: array(&tags["Tags"]),
                    user_id: None,
                    enable_date: None,
                    drift: 0,
                };
                mfa::put(&self.host, &ctx.sandbox, &account, &device);
                // The seed is a blob holding base32 text, and is never returned again.
                let seed = STANDARD.encode(mfa::base32(&device.seed));
                json!({"VirtualMFADevice": {
                    "SerialNumber": serial, "Base32StringSeed": seed, "Tags": device.tags,
                }})
            }
            "DeleteVirtualMFADevice" => {
                let d = self.device(ctx, required(input, "SerialNumber")?)?;
                if d.user_id.is_some() {
                    return Err(conflict(
                        "DeleteConflict",
                        "MFA Device must be deactivated before it can be deleted.",
                    ));
                }
                mfa::delete(&self.host, &ctx.sandbox, &account, &d.serial);
                json!({})
            }
            "EnableMFADevice" => {
                let user = self.load(ctx, "user", required(input, "UserName")?)?;
                let mut d = self.device(ctx, required(input, "SerialNumber")?)?;
                if d.user_id.is_some() {
                    return Err(exists("MFA Device is already in use.".into()));
                }
                let id = user.body["UserId"].as_str().unwrap_or_default();
                let held = self.devices(ctx);
                if held
                    .iter()
                    .filter(|d| d.user_id.as_deref() == Some(id))
                    .count()
                    >= MAX_MFA_PER_USER
                {
                    return Err(limit("MFADevicesPerUser", MAX_MFA_PER_USER));
                }
                self.codes(input, &d, mfa::ENABLE_WINDOW)?;
                d.user_id = Some(id.to_string());
                d.enable_date = Some(stamp(self.host.clock.now()));
                d.drift = 0;
                mfa::put(&self.host, &ctx.sandbox, &account, &d);
                json!({})
            }
            "ResyncMFADevice" => {
                let user = self.load(ctx, "user", required(input, "UserName")?)?;
                let mut d = self.own_device(ctx, input, &user)?;
                d.drift = self.codes(input, &d, mfa::RESYNC_WINDOW)?;
                mfa::put(&self.host, &ctx.sandbox, &account, &d);
                json!({})
            }
            "DeactivateMFADevice" => {
                let user = self.user_of(ctx, input)?;
                let mut d = self.own_device(ctx, input, &user)?;
                d.user_id = None;
                d.enable_date = None;
                mfa::put(&self.host, &ctx.sandbox, &account, &d);
                json!({})
            }
            "ListMFADevices" => {
                let user = self.user_of(ctx, input)?;
                let id = user.body["UserId"].as_str();
                let items = self
                    .devices(ctx)
                    .iter()
                    .filter(|d| d.user_id.as_deref() == id)
                    .map(|d| listed(&user, d))
                    .collect();
                page(input, "MFADevices", items)
            }
            "GetMFADevice" => {
                let d = self.device(ctx, required(input, "SerialNumber")?)?;
                let user = d
                    .user_id
                    .as_deref()
                    .and_then(|id| self.user_by_id(ctx, id))
                    .filter(|u| input.body_str("UserName").is_none_or(|n| n == u.name))
                    .ok_or_else(|| {
                        no_such_entity(format!(
                            "MFA Device with serial number {} is not assigned.",
                            d.serial
                        ))
                    })?;
                listed(&user, &d)
            }
            "ListVirtualMFADevices" => {
                let wanted = input.body_str("AssignmentStatus").unwrap_or("Any");
                let items = self
                    .devices(ctx)
                    .iter()
                    .filter(|d| match wanted {
                        "Assigned" => d.user_id.is_some(),
                        "Unassigned" => d.user_id.is_none(),
                        _ => true,
                    })
                    .map(|d| {
                        let mut v = json!({"SerialNumber": d.serial});
                        if let Some(u) =
                            d.user_id.as_deref().and_then(|id| self.user_by_id(ctx, id))
                        {
                            v["User"] = view(&u);
                            v["EnableDate"] = json!(d.enable_date);
                        }
                        v
                    })
                    .collect();
                page(input, "VirtualMFADevices", items)
            }
            "TagMFADevice" | "UntagMFADevice" => {
                let mut d = self.device(ctx, required(input, "SerialNumber")?)?;
                let mut body = json!({"Tags": d.tags});
                retag(&mut body, input)?;
                d.tags = array(&body["Tags"]);
                mfa::put(&self.host, &ctx.sandbox, &account, &d);
                json!({})
            }
            "ListMFADeviceTags" => {
                let d = self.device(ctx, required(input, "SerialNumber")?)?;
                page(input, "Tags", d.tags)
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}
