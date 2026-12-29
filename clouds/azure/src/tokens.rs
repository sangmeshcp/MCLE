//! Entra ID access tokens: RS256 JWTs whose key is served at the tenant's `discovery/keys`.

use mcle_sdk::Host;
use serde_json::{json, Value};
use uuid::Uuid;

pub const LIFETIME_SECS: i64 = 3599;

/// Resource (audience) for a v2 scope such as `https://management.azure.com/.default`.
pub fn resource_from_scope(scope: &str) -> String {
    let first = scope.split_whitespace().next().unwrap_or("");
    first.strip_suffix("/.default").unwrap_or(first).to_string()
}

/// Stable object id for an application or managed identity, in the version 4 form Entra's
/// ids have, which clients check.
pub fn object_id(client_id: &str) -> String {
    let hashed = Uuid::new_v5(&Uuid::NAMESPACE_OID, client_id.as_bytes());
    as_version_4(&hashed.to_string())
}

/// `id` with the version and variant bits of a random UUID; anything else unchanged.
pub(crate) fn as_version_4(id: &str) -> String {
    match Uuid::parse_str(id) {
        Ok(u) => uuid::Builder::from_random_bytes(u.into_bytes())
            .into_uuid()
            .to_string(),
        Err(_) => id.to_string(),
    }
}

/// Mints an access token for `client_id` in `tenant` for `resource`; `extra` claims are
/// merged in (e.g. the federated subject). Returns (token, expires_on unix seconds).
pub fn access_token(
    host: &Host,
    tenant: &str,
    client_id: &str,
    resource: &str,
    extra: Value,
) -> (String, i64) {
    let now = host.clock.now().unix_timestamp();
    let oid = object_id(client_id);
    let mut claims = json!({
        "aud": resource,
        "iss": format!("https://sts.windows.net/{tenant}/"),
        "iat": now,
        "nbf": now,
        "exp": now + LIFETIME_SECS,
        "appid": client_id,
        "azp": client_id,
        "oid": oid,
        "sub": oid,
        "tid": tenant,
        "idtyp": "app",
        "ver": "1.0",
    });
    if let (Some(c), Some(e)) = (claims.as_object_mut(), extra.as_object()) {
        c.extend(e.clone());
    }
    (sign(&claims), now + LIFETIME_SECS)
}

/// Every tenant and sandbox shares one key: access tokens here carry no sandbox, and a
/// verifier fetches the keys without naming one.
fn signer() -> Option<std::sync::Arc<mcle_identity::RsaSigner>> {
    mcle_identity::shared_signer("azure-entra")
}

pub fn sign(claims: &Value) -> String {
    signer().map(|k| k.sign(claims)).unwrap_or_default()
}

/// The JWK set that verifies [`sign`]ed tokens.
pub fn jwks() -> Value {
    signer().map_or_else(|| json!({"keys": []}), |k| k.jwks())
}

/// `false` only for a token that names this process's key and that it did not sign.
pub fn accepts(token: &str) -> bool {
    signer().is_none_or(|k| k.accepts(token))
}

/// Claims of a token [`sign`] produced; expiry and audience are the caller's to check.
pub fn verify(token: &str) -> Option<Value> {
    signer()?.verify(token)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn scope_and_oid() {
        assert_eq!(
            resource_from_scope("https://management.azure.com/.default"),
            "https://management.azure.com"
        );
        assert_eq!(resource_from_scope("api://x/.default other"), "api://x");
        assert_eq!(object_id("c1"), object_id("c1"));
        assert_ne!(object_id("c1"), object_id("c2"));
        let id = Uuid::parse_str(&object_id("c1")).unwrap();
        assert_eq!(id.get_version_num(), 4);
        assert_eq!(id.get_variant(), uuid::Variant::RFC4122);
    }
}
