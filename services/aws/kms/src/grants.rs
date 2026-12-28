//! Grants on a key.

use crate::{err, not_found, validation, Kms};
use mcle_cloud_aws::grants::store;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

const OPERATIONS: &[&str] = &[
    "Decrypt",
    "Encrypt",
    "GenerateDataKey",
    "GenerateDataKeyWithoutPlaintext",
    "ReEncryptFrom",
    "ReEncryptTo",
    "Sign",
    "Verify",
    "GetPublicKey",
    "CreateGrant",
    "RetireGrant",
    "DescribeKey",
    "GenerateDataKeyPair",
    "GenerateDataKeyPairWithoutPlaintext",
    "GenerateMac",
    "VerifyMac",
    "DeriveSharedSecret",
];

fn bad_grant(msg: &str) -> CloudError {
    err(ErrorKind::InvalidArgument, "InvalidGrantIdException", msg)
}

fn public(grant: &Value) -> Value {
    let mut g = grant.clone();
    if let Some(o) = g.as_object_mut() {
        o.remove("_token");
    }
    g
}

impl Kms {
    pub(crate) fn grant_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        let grants = store(&self.host);
        let sb = &ctx.sandbox;
        let key =
            |id: &str| -> Result<String, CloudError> { Ok(Self::arn_of(&self.find(ctx, id)?)) };
        let all = |prefix: &str| {
            let mut all = grants.list(sb, prefix);
            all.sort_by(|a, b| a.0.cmp(&b.0));
            all
        };
        let page = |found: Vec<Value>| {
            let limit = b["Limit"].as_u64().unwrap_or(50).clamp(1, 100) as usize;
            let start: usize = b["Marker"]
                .as_str()
                .and_then(|m| m.parse().ok())
                .unwrap_or(0);
            let more = found.len() > start.saturating_add(limit);
            let shown: Vec<&Value> = found.iter().skip(start).take(limit).collect();
            let mut out = json!({"Grants": shown, "Truncated": more});
            if more {
                out["NextMarker"] = json!((start + limit).to_string());
            }
            out
        };
        let key_id = b["KeyId"].as_str().unwrap_or_default();
        Ok(match op {
            "CreateGrant" => {
                if !b["Constraints"].is_null() {
                    return Err(validation("MCLE does not support grant constraints"));
                }
                let rec = self.find(ctx, key_id)?;
                let arn = Self::arn_of(&rec);
                let grantee = b["GranteePrincipal"].as_str().unwrap_or_default();
                if !grantee.starts_with("arn:") {
                    return Err(validation("GranteePrincipal must be a principal ARN"));
                }
                let operations = b["Operations"].as_array().cloned().unwrap_or_default();
                if operations.is_empty()
                    || !operations
                        .iter()
                        .all(|o| o.as_str().is_some_and(|o| OPERATIONS.contains(&o)))
                {
                    return Err(validation("Operations holds an invalid grant operation"));
                }
                let mut grant = json!({
                    "KeyId": arn, "GranteePrincipal": grantee, "Operations": operations,
                    "IssuingAccount": arn.split(':').nth(4).map(|a| format!("arn:aws:iam::{a}:root")),
                    "CreationDate": self.host.clock.now().unix_timestamp(),
                });
                for k in ["RetiringPrincipal", "Name"] {
                    if let Some(v) = b.get(k) {
                        grant[k] = v.clone();
                    }
                }
                // A retry with the same name and terms is the same grant.
                let same = |g: &Value| {
                    [
                        "GranteePrincipal",
                        "Operations",
                        "RetiringPrincipal",
                        "Name",
                    ]
                    .iter()
                    .all(|k| g.get(*k) == grant.get(*k))
                };
                let found = all(&format!("{arn}/"))
                    .into_iter()
                    .find(|(_, g)| !b["Name"].is_null() && same(g));
                if let Some((_, g)) = found {
                    return Ok(json!({"GrantId": g["GrantId"], "GrantToken": g["_token"]}));
                }
                let id = format!(
                    "{}{}",
                    self.host.ids.uuid().simple(),
                    self.host.ids.uuid().simple()
                );
                let token = self.host.ids.alnum(64);
                grant["GrantId"] = json!(id);
                grant["_token"] = json!(token);
                grants
                    .put(sb, &format!("{arn}/{id}"), &grant)
                    .map_err(|e| CloudError::internal(e.to_string()))?;
                json!({"GrantId": id, "GrantToken": token})
            }
            "ListGrants" => {
                let arn = key(key_id)?;
                let wanted = |k: &str, g: &Value| b[k].is_null() || g[k] == b[k];
                page(
                    all(&format!("{arn}/"))
                        .into_iter()
                        .filter(|(_, g)| wanted("GrantId", g) && wanted("GranteePrincipal", g))
                        .map(|(_, g)| public(&g))
                        .collect(),
                )
            }
            "ListRetirableGrants" => {
                let retiring = b["RetiringPrincipal"].as_str().unwrap_or_default();
                page(
                    all("arn:")
                        .into_iter()
                        .filter(|(_, g)| g["RetiringPrincipal"] == retiring)
                        .map(|(_, g)| public(&g))
                        .collect(),
                )
            }
            "RevokeGrant" => {
                let at = format!(
                    "{}/{}",
                    key(key_id)?,
                    b["GrantId"].as_str().unwrap_or_default()
                );
                grants
                    .delete(sb, &at)
                    .ok_or_else(|| not_found("Grant ID not found"))?;
                json!({})
            }
            "RetireGrant" => {
                let at = match b["GrantToken"].as_str() {
                    Some(token) => all("arn:")
                        .into_iter()
                        .find(|(_, g)| g["_token"] == token)
                        .map(|(k, _)| k)
                        .ok_or_else(|| {
                            err(
                                ErrorKind::InvalidArgument,
                                "InvalidGrantTokenException",
                                "The grant token is not valid",
                            )
                        })?,
                    None => format!(
                        "{}/{}",
                        key(key_id)?,
                        b["GrantId"].as_str().unwrap_or_default()
                    ),
                };
                grants
                    .delete(sb, &at)
                    .ok_or_else(|| bad_grant("Grant ID not found"))?;
                json!({})
            }
            _ => return Err(CloudError::not_implemented("kms", op)),
        })
    }
}
