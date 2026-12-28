//! Service accounts and their keys.

use crate::{error, failed_precondition, not_found, x509, Iam};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use mcle_cloud_gcp::{digits, iam, identity, ts};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_RSA_SHA256};
use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
use rsa::traits::PublicKeyParts;
use rsa::{BoxedUint, Generate, PrivateKey, PublicKey};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

fn key_not_found(name: &str) -> CloudError {
    not_found(format!("Key {name} not found."))
}

fn check_etag(account: &Value, sent: &Value) -> Result<(), CloudError> {
    match sent.as_str() {
        Some(etag) if !etag.is_empty() && account["etag"] != etag => Err(error(
            ErrorKind::Conflict,
            "ABORTED",
            "The etag did not match the current service account.",
        )),
        _ => Ok(()),
    }
}

/// A self-signed certificate for a key Google would have generated.
fn certificate(pem: &str, email: &str, now: OffsetDateTime) -> Result<String, CloudError> {
    let internal = |e: rcgen::Error| CloudError::internal(e.to_string());
    let pair = KeyPair::from_pem_and_sign_algo(pem, &PKCS_RSA_SHA256).map_err(internal)?;
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, email);
    params.not_before = now;
    params.not_after = rcgen::date_time_ymd(9999, 12, 31);
    Ok(params.self_signed(&pair).map_err(internal)?.pem())
}

/// The `publicKeyData` that `publicKeyType` asks for.
fn public_key_data(key: &Value, kind: Option<&str>) -> Result<Option<Value>, CloudError> {
    let number = |field: &str| {
        let bytes = URL_SAFE_NO_PAD
            .decode(key[field].as_str().unwrap_or_default())
            .unwrap_or_default();
        BoxedUint::from_be_slice_vartime(&bytes)
    };
    match kind {
        None | Some("TYPE_NONE") => Ok(None),
        // Keys generated before certificates were kept have none.
        Some("TYPE_X509_PEM_FILE") => Ok(key.get("publicKeyData").cloned()),
        Some("TYPE_RAW_PUBLIC_KEY") => {
            let pem = PublicKey::new(number("_n"), number("_e"))
                .ok()
                .and_then(|k| k.to_public_key_pem(LineEnding::LF).ok())
                .ok_or_else(|| CloudError::internal("stored key is not an RSA key"))?;
            Ok(Some(json!(STANDARD.encode(pem))))
        }
        Some(other) => Err(error(
            ErrorKind::InvalidArgument,
            "INVALID_ARGUMENT",
            format!("Invalid value for publicKeyType: {other}"),
        )),
    }
}

/// A key as `get` and `list` show it.
fn key_view(key: &Value) -> Value {
    let mut k = key.clone();
    if let Some(o) = k.as_object_mut() {
        o.retain(|f, _| !f.starts_with('_') && f != "privateKeyData" && f != "publicKeyData");
    }
    k
}

impl Iam {
    /// The account addressed by `projects/{p}/serviceAccounts/{email or uniqueId}` (`p` may be `-`).
    pub(crate) fn find(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let project = input.param("projectsId").unwrap_or("-");
        let id = input.param("serviceAccountsId").unwrap_or_default();
        identity::accounts(&self.host)
            .list(&ctx.sandbox, "")
            .into_iter()
            .map(|(_, a)| a)
            .find(|a| {
                (project == "-" || a["projectId"] == project)
                    && (a["email"] == id || a["uniqueId"] == id)
            })
            .ok_or_else(|| {
                not_found(format!(
                    "Service account projects/{project}/serviceAccounts/{id} not found."
                ))
            })
    }

    fn save(&self, ctx: &RequestContext, account: &mut Value) -> Result<(), CloudError> {
        account["etag"] = json!(STANDARD.encode(self.host.ids.alnum(12)));
        let key = format!(
            "{}/{}",
            account["projectId"].as_str().unwrap_or_default(),
            account["email"].as_str().unwrap_or_default()
        );
        identity::accounts(&self.host).put(&ctx.sandbox, &key, account)?;
        Ok(())
    }

    fn create(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let project = input.param("projectsId").unwrap_or_default();
        let account_id = input.body_str("accountId").unwrap_or_default();
        let valid = (6..=30).contains(&account_id.len())
            && account_id.starts_with(|c: char| c.is_ascii_lowercase())
            && account_id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !valid {
            return Err(error(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", format!("Account ID {account_id:?} must be 6-30 lowercase letters, digits or hyphens, starting with a letter.")));
        }
        let email = format!("{account_id}@{project}.iam.gserviceaccount.com");
        let sa = input
            .body
            .get("serviceAccount")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let unique = digits(&self.host, 21);
        let account = json!({
            "name": format!("projects/{project}/serviceAccounts/{email}"),
            "projectId": project,
            "uniqueId": unique,
            "email": email,
            "displayName": sa.get("displayName").cloned().unwrap_or(json!("")),
            "description": sa.get("description").cloned().unwrap_or(Value::Null),
            "etag": STANDARD.encode(self.host.ids.alnum(12)),
            "oauth2ClientId": unique,
            "disabled": false,
        });
        if !identity::accounts(&self.host).insert_new(
            &ctx.sandbox,
            &format!("{project}/{email}"),
            &account,
        )? {
            return Err(error(ErrorKind::AlreadyExists, "ALREADY_EXISTS", format!("Service account {account_id} already exists within project projects/{project}.")));
        }
        Ok(account)
    }

    /// `patch` follows its `updateMask`; `update` replaces the display name and description,
    /// which are all of an account that can change.
    fn modify(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        replace: bool,
    ) -> Result<Value, CloudError> {
        let mut account = self.find(ctx, input)?;
        let patch = if replace {
            input.body.clone()
        } else {
            input
                .body
                .get("serviceAccount")
                .cloned()
                .unwrap_or_else(|| json!({}))
        };
        check_etag(&account, &patch["etag"])?;
        let fields: Vec<String> = if replace {
            vec!["displayName".into(), "description".into()]
        } else {
            input
                .body_str("updateMask")
                .unwrap_or("displayName,description")
                .split(',')
                .map(|f| f.trim().replace("display_name", "displayName"))
                .collect()
        };
        for field in &fields {
            if !matches!(field.as_str(), "displayName" | "description") {
                return Err(error(
                    ErrorKind::InvalidArgument,
                    "INVALID_ARGUMENT",
                    format!("Field {field} of a service account cannot be updated."),
                ));
            }
            match patch.get(field) {
                Some(v) => account[field] = v.clone(),
                None if replace || input.body_str("updateMask").is_some() => {
                    account[field] = json!("");
                }
                None => {}
            }
        }
        self.save(ctx, &mut account)?;
        Ok(account)
    }

    fn set_disabled(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        disabled: bool,
    ) -> Result<Value, CloudError> {
        let mut account = self.find(ctx, input)?;
        account["disabled"] = json!(disabled);
        self.save(ctx, &mut account)?;
        Ok(json!({}))
    }

    fn delete(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let account = self.find(ctx, input)?;
        identity::deleted_accounts(&self.host).put(
            &ctx.sandbox,
            account["uniqueId"].as_str().unwrap_or_default(),
            &json!({"account": account, "deletedAt": ts(self.host.clock.now())}),
        )?;
        identity::accounts(&self.host).delete(
            &ctx.sandbox,
            &format!(
                "{}/{}",
                account["projectId"].as_str().unwrap_or_default(),
                account["email"].as_str().unwrap_or_default()
            ),
        );
        iam::remove_names(&self.host, &ctx.sandbox, &account_name(&account));
        Ok(json!({}))
    }

    /// Deleted accounts are restored by unique id, within 30 days.
    fn undelete(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let id = input.param("serviceAccountsId").unwrap_or_default();
        let store = identity::deleted_accounts(&self.host);
        let expired = |d: &Value| {
            d["deletedAt"]
                .as_str()
                .and_then(|t| time::OffsetDateTime::parse(t, &Rfc3339).ok())
                .is_some_and(|t| self.host.clock.now() > t + identity::ACCOUNT_RETENTION)
        };
        let gone = store
            .get(&ctx.sandbox, id)
            .filter(|d| {
                let project = input.param("projectsId").unwrap_or("-");
                !expired(d) && (project == "-" || d["account"]["projectId"] == project)
            })
            .ok_or_else(|| not_found(format!("No deleted service account with unique id {id}.")))?;
        let mut account = gone["account"].clone();
        let key = format!(
            "{}/{}",
            account["projectId"].as_str().unwrap_or_default(),
            account["email"].as_str().unwrap_or_default()
        );
        if identity::accounts(&self.host)
            .get(&ctx.sandbox, &key)
            .is_some()
        {
            return Err(failed_precondition(format!(
                "A new service account named {} exists.",
                account["email"].as_str().unwrap_or_default()
            )));
        }
        self.save(ctx, &mut account)?;
        store.delete(&ctx.sandbox, id);
        Ok(json!({ "restoredAccount": account }))
    }

    fn create_key(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let account = self.find(ctx, input)?;
        let file_type = input
            .body_str("privateKeyType")
            .filter(|t| *t != "TYPE_UNSPECIFIED")
            .unwrap_or("TYPE_GOOGLE_CREDENTIALS_FILE");
        if file_type != "TYPE_GOOGLE_CREDENTIALS_FILE" {
            return Err(CloudError::new(
                ErrorKind::NotImplemented,
                format!("MCLE issues only TYPE_GOOGLE_CREDENTIALS_FILE keys, not {file_type}."),
            ));
        }
        let algorithm = input
            .body_str("keyAlgorithm")
            .filter(|t| *t != "KEY_ALG_UNSPECIFIED")
            .unwrap_or("KEY_ALG_RSA_2048");
        if algorithm != "KEY_ALG_RSA_2048" {
            return Err(CloudError::new(
                ErrorKind::NotImplemented,
                format!("MCLE issues only KEY_ALG_RSA_2048 keys, not {algorithm}."),
            ));
        }
        let email = account["email"].as_str().unwrap_or_default();
        let key_id = self.host.ids.hex(40);
        let private = PrivateKey::generate();
        let pem = private
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|e| CloudError::internal(e.to_string()))?;
        let file = json!({
            "type": "service_account",
            "project_id": account["projectId"],
            "private_key_id": key_id,
            "private_key": pem.as_str(),
            "client_email": email,
            "client_id": account["uniqueId"],
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": format!("{}/token", ctx.public_base_url),
            "auth_provider_x509_cert_url": "https://www.googleapis.com/oauth2/v1/certs",
            "client_x509_cert_url": format!("https://www.googleapis.com/robot/v1/metadata/x509/{email}"),
            "universe_domain": "googleapis.com",
        });
        let cert = certificate(&pem, email, self.host.clock.now())?;
        let mut key = json!({
            "name": format!("{}/keys/{key_id}", account_name(&account)),
            "publicKeyData": STANDARD.encode(cert),
            "keyAlgorithm": algorithm,
            "validAfterTime": ts(self.host.clock.now()),
            "validBeforeTime": "9999-12-31T23:59:59Z",
            "keyOrigin": "GOOGLE_PROVIDED",
            "keyType": "USER_MANAGED",
            "disabled": false,
            "_n": URL_SAFE_NO_PAD.encode(private.n_bytes()),
            "_e": URL_SAFE_NO_PAD.encode(private.e_bytes()),
        });
        self.put_key(ctx, &account, &key_id, &key)?;
        key = key_view(&key);
        key["privateKeyType"] = json!(file_type);
        key["privateKeyData"] = json!(STANDARD.encode(file.to_string()));
        Ok(key)
    }

    fn upload_key(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let account = self.find(ctx, input)?;
        let bad = || {
            error(
                ErrorKind::InvalidArgument,
                "INVALID_ARGUMENT",
                "publicKeyData must be a base64 X.509 certificate in PEM holding an RSA key of at least 2048 bits.",
            )
        };
        let sent = input.body_str("publicKeyData").ok_or_else(bad)?;
        let pem = STANDARD
            .decode(sent)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .ok_or_else(bad)?;
        let cert = x509::parse(&pem).ok_or_else(bad)?;
        if cert.modulus.len() < 256 {
            return Err(bad());
        }
        let key_id = self.host.ids.hex(40);
        let key = json!({
            "name": format!("{}/keys/{key_id}", account_name(&account)),
            "keyAlgorithm": match cert.modulus.len() {
                256 => "KEY_ALG_RSA_2048",
                _ => "KEY_ALG_UNSPECIFIED",
            },
            "validAfterTime": ts(cert.not_before),
            "validBeforeTime": ts(cert.not_after),
            "keyOrigin": "USER_PROVIDED",
            "keyType": "USER_MANAGED",
            "disabled": false,
            "publicKeyData": sent,
            "_n": URL_SAFE_NO_PAD.encode(&cert.modulus),
            "_e": URL_SAFE_NO_PAD.encode(&cert.exponent),
        });
        self.put_key(ctx, &account, &key_id, &key)?;
        Ok(key_view(&key))
    }

    fn put_key(
        &self,
        ctx: &RequestContext,
        account: &Value,
        key_id: &str,
        key: &Value,
    ) -> Result<(), CloudError> {
        let unique = account["uniqueId"].as_str().unwrap_or_default();
        identity::keys(&self.host).put(&ctx.sandbox, &format!("{unique}/{key_id}"), key)?;
        Ok(())
    }

    fn key(&self, ctx: &RequestContext, input: &OpInput) -> Result<(String, Value), CloudError> {
        let account = self.find(ctx, input)?;
        let id = format!(
            "{}/{}",
            account["uniqueId"].as_str().unwrap_or_default(),
            input.param("keysId").unwrap_or_default()
        );
        identity::keys(&self.host)
            .get(&ctx.sandbox, &id)
            .filter(|k| k["deleted"] != true)
            .map(|k| (id.clone(), k))
            .ok_or_else(|| key_not_found(&id))
    }

    pub(crate) fn account_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let keys = identity::keys(&self.host);
        Ok(match op {
            "actAs" => {
                self.find(ctx, input)?;
                json!({})
            }
            "create" => self.create(ctx, input)?,
            "get" => self.find(ctx, input)?,
            "list" => {
                let project = input.param("projectsId").unwrap_or_default();
                let accounts: Vec<Value> = identity::accounts(&self.host)
                    .list(&ctx.sandbox, &format!("{project}/"))
                    .into_iter()
                    .map(|(_, a)| a)
                    .collect();
                crate::page(input, "accounts", accounts, 100)?
            }
            "patch" => self.modify(ctx, input, false)?,
            "update" => self.modify(ctx, input, true)?,
            "disable" => self.set_disabled(ctx, input, true)?,
            "enable" => self.set_disabled(ctx, input, false)?,
            "delete" => self.delete(ctx, input)?,
            "undelete" => self.undelete(ctx, input)?,
            "keys.create" => self.create_key(ctx, input)?,
            "keys.upload" => self.upload_key(ctx, input)?,
            "keys.list" => {
                let account = self.find(ctx, input)?;
                let unique = account["uniqueId"].as_str().unwrap_or_default();
                let listed: Vec<Value> = keys
                    .list(&ctx.sandbox, &format!("{unique}/"))
                    .into_iter()
                    .filter(|(_, k)| k["deleted"] != true)
                    .filter(|_| input.query("keyTypes") != Some("SYSTEM_MANAGED"))
                    .map(|(_, k)| key_view(&k))
                    .collect();
                json!({ "keys": listed })
            }
            "keys.get" => {
                let (_, key) = self.key(ctx, input)?;
                let mut view = key_view(&key);
                if let Some(data) = public_key_data(&key, input.query("publicKeyType"))? {
                    view["publicKeyData"] = data;
                }
                view
            }
            "keys.delete" => {
                let (id, _) = self.key(ctx, input)?;
                keys.put(&ctx.sandbox, &id, &json!({"deleted": true}))?;
                json!({})
            }
            "keys.disable" | "keys.enable" => {
                let (id, mut key) = self.key(ctx, input)?;
                key["disabled"] = json!(op == "keys.disable");
                keys.put(&ctx.sandbox, &id, &key)?;
                json!({})
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

fn account_name(account: &Value) -> String {
    account["name"].as_str().unwrap_or_default().to_string()
}
