//! A user's credentials: API keys, auth tokens, customer secret keys and SMTP credentials.
//! They are records with a generated secret; MCLE does not check requests against them.

use crate::{not_found, Identity};
use mcle_cloud_oci::{hash, identity};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;

/// A credential kind: record kind, operation noun, id path parameter, the field holding the
/// secret (returned once) and how many a user may have.
struct Credential {
    kind: &'static str,
    noun: &'static str,
    param: &'static str,
    secret: &'static str,
    max: usize,
}

const CREDENTIALS: [Credential; 4] = [
    Credential {
        kind: "apiKey",
        noun: "ApiKey",
        param: "fingerprint",
        secret: "",
        max: 3,
    },
    Credential {
        kind: "authToken",
        noun: "AuthToken",
        param: "authTokenId",
        secret: "token",
        max: 2,
    },
    Credential {
        kind: "customerSecretKey",
        noun: "CustomerSecretKey",
        param: "customerSecretKeyId",
        secret: "key",
        max: 2,
    },
    Credential {
        kind: "smtpCredential",
        noun: "SmtpCredential",
        param: "smtpCredentialId",
        secret: "password",
        max: 2,
    },
];

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidParameter")
}

impl Identity {
    /// Serves credential operation `op`; `None` for other operations.
    pub(crate) fn credential_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        let (verb, c) = ["Create", "Upload", "List", "Update", "Delete"]
            .iter()
            .find_map(|v| {
                let noun = op.strip_prefix(v)?;
                let c = CREDENTIALS
                    .iter()
                    .find(|c| noun == c.noun || noun.strip_suffix('s') == Some(c.noun))?;
                Some((*v, c))
            })?;
        Some(self.credential(ctx, verb, c, input))
    }

    fn credential(
        &self,
        ctx: &RequestContext,
        verb: &str,
        c: &Credential,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let user_id = input.param("userId").unwrap_or_default();
        let user = self.get(ctx, "user", user_id)?;
        let now = self.host.clock.now().format(&Rfc3339).unwrap_or_default();
        let mine = || -> Vec<Value> {
            identity::all(&self.host, sb, c.kind)
                .into_iter()
                .filter(|r| r["userId"] == user_id)
                .collect()
        };
        let param = input.param(c.param).unwrap_or_default();
        let key = |id: &str| format!("{}/{user_id}/{id}", c.kind);
        let found = || {
            identity::store(&self.host)
                .get(sb, &key(param))
                .ok_or_else(|| not_found(c.kind, param))
        };
        let hidden = |mut v: Value| {
            if let Some(o) = v.as_object_mut() {
                o.remove(c.secret);
            }
            v
        };
        match verb {
            "List" => Ok(OpOutput::json(json!(mine()
                .into_iter()
                .map(hidden)
                .collect::<Vec<_>>()))),
            "Create" | "Upload" => {
                if mine().len() >= c.max {
                    return Err(CloudError::new(
                        ErrorKind::Conflict,
                        format!("A user can have at most {} of these", c.max),
                    )
                    .with_code("LimitExceeded")
                    .with_status(400));
                }
                let id = format!("ocid1.credential.oc1..{}", self.host.ids.hex(60));
                let description = input.body_str("description").unwrap_or_default();
                if matches!(c.kind, "authToken" | "smtpCredential") && description.is_empty() {
                    return Err(invalid("description is required"));
                }
                let mut v = json!({
                    "id": id, "userId": user_id, "description": description,
                    "timeCreated": now, "timeExpires": null, "lifecycleState": "ACTIVE",
                    "inactiveStatus": null,
                });
                let record = match c.kind {
                    "apiKey" => {
                        let pem = input.body_str("key").unwrap_or_default();
                        let fingerprint = hash::key_fingerprint(pem)
                            .ok_or_else(|| invalid("key must be an RSA public key in PEM"))?;
                        if mine()
                            .iter()
                            .any(|k| k["fingerprint"] == fingerprint.as_str())
                        {
                            return Err(CloudError::new(
                                ErrorKind::Conflict,
                                "The key has already been uploaded",
                            )
                            .with_code("ApiKeyAlreadyExists"));
                        }
                        let tenancy = Self::tenancy(ctx);
                        v = json!({
                            "keyId": format!("{tenancy}/{user_id}/{fingerprint}"),
                            "keyValue": pem, "fingerprint": fingerprint, "userId": user_id,
                            "timeCreated": now, "lifecycleState": "ACTIVE",
                            "inactiveStatus": null,
                        });
                        fingerprint
                    }
                    _ => {
                        if c.kind == "smtpCredential" {
                            let name = user["name"].as_str().unwrap_or_default();
                            v["username"] = json!(format!(
                                "{name}@{}.{}",
                                Self::tenancy(ctx),
                                &id[id.len() - 6..]
                            ));
                        }
                        if c.kind == "customerSecretKey" {
                            v["displayName"] =
                                json!(input.body_str("displayName").unwrap_or_default());
                            v["id"] = json!(self.host.ids.hex(40));
                        }
                        v[c.secret] = json!(self.host.ids.alnum(32));
                        v["id"].as_str().unwrap_or_default().to_string()
                    }
                };
                identity::store(&self.host).put(sb, &key(&record), &v)?;
                Ok(crate::one(v))
            }
            "Update" => {
                let mut v = found()?;
                for f in ["description", "displayName"] {
                    if let Some(x) = input.body.get(f).filter(|x| x.is_string()) {
                        v[f] = x.clone();
                    }
                }
                identity::store(&self.host).put(sb, &key(param), &v)?;
                Ok(crate::one(hidden(v)))
            }
            _ => {
                found()?;
                identity::store(&self.host).delete(sb, &key(param));
                Ok(OpOutput::empty(204))
            }
        }
    }
}
