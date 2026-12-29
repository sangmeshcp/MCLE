//! OAuth access tokens issued by the token, metadata, STS and IAM Credentials endpoints.

use crate::identity;
use mcle_sdk::{Host, SandboxId, Store};
use serde::{Deserialize, Serialize};

pub const NS: &str = "gcp-oauth-tokens";
pub const LIFETIME_SECS: i64 = 3600;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Token {
    /// Service account email, or a `principal://` federated identity.
    pub subject: String,
    pub scope: String,
    pub expires_at: i64,
}

fn store(host: &Host) -> Store<Token> {
    Store::new(host.state.clone(), NS)
}

/// Issues an opaque `ya29.` access token for `subject`; returns (token, record).
pub fn issue(host: &Host, subject: &str, scope: &str) -> (String, Token) {
    let token = format!("ya29.mcle-{}", host.ids.alnum(120));
    let rec = Token {
        subject: subject.to_string(),
        scope: scope.to_string(),
        expires_at: host.clock.now().unix_timestamp() + LIFETIME_SECS,
    };
    let _ = store(host).put(&SandboxId::default(), &token, &rec);
    (token, rec)
}

pub fn lookup(host: &Host, token: &str) -> Option<Token> {
    store(host).get(&SandboxId::default(), token)
}

/// IAM member string for a token subject.
pub fn member(subject: &str) -> String {
    if subject.starts_with("principal://") || subject.starts_with("user:") {
        subject.to_string()
    } else {
        format!("serviceAccount:{subject}")
    }
}

/// Signed OIDC ID token for `subject`, as returned by the token, metadata and
/// IAM Credentials endpoints.
pub fn id_token(
    host: &Host,
    sb: &SandboxId,
    subject: &str,
    audience: &str,
    include_email: bool,
) -> String {
    let now = host.clock.now().unix_timestamp();
    let mut claims = serde_json::json!({
        "iss": "https://accounts.google.com",
        "aud": audience,
        "azp": subject,
        "sub": identity::unique_id(host, sb, subject),
        "iat": now,
        "exp": now + LIFETIME_SECS,
    });
    if include_email {
        claims["email"] = subject.into();
        claims["email_verified"] = true.into();
    }
    sign(&claims)
}

fn signer() -> Option<std::sync::Arc<mcle_identity::RsaSigner>> {
    mcle_identity::shared_signer("google-oauth")
}

fn sign(claims: &serde_json::Value) -> String {
    signer().map(|k| k.sign(claims)).unwrap_or_default()
}

/// `false` only for a token that names this process's key and that it did not sign.
pub fn accepts(token: &str) -> bool {
    signer().is_none_or(|k| k.accepts(token))
}

/// The JWK set that verifies [`id_token`]s, served as `/oauth2/v3/certs`.
pub fn jwks() -> serde_json::Value {
    signer().map_or_else(|| serde_json::json!({"keys": []}), |k| k.jwks())
}

/// OAuth 2.0 token response body.
pub fn oauth_response(token: &str) -> serde_json::Value {
    serde_json::json!({"access_token": token, "expires_in": LIFETIME_SECS - 1, "token_type": "Bearer"})
}

/// OAuth 2.0 error body (`{"error": .., "error_description": ..}`), which is what
/// google-auth parses on token endpoints, instead of the google.rpc.Status envelope.
pub fn oauth_error(error: &str, description: &str) -> mcle_sdk::OpOutput {
    mcle_sdk::OpOutput::json_status(
        400,
        serde_json::json!({"error": error, "error_description": description}),
    )
}
