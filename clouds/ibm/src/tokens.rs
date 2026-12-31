//! IAM access tokens shared by the IAM token endpoint and the VPC metadata service.

use mcle_identity::JwtSigner;
use mcle_sdk::Host;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

pub const LIFETIME_SECS: i64 = 3600;
pub const REFRESH_LIFETIME_SECS: i64 = 30 * 24 * 3600;
pub const DEFAULT_PROFILE_ID: &str = "Profile-00000000-0000-0000-0000-00000000mcle";

fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(48)
        .collect()
}

/// IAM id for a service ID derived from an API key (`iam-ServiceId-…`).
pub fn service_id(apikey: &str) -> String {
    format!("iam-ServiceId-{}", sanitize(apikey))
}

/// IAM id for a trusted profile id or name (`iam-Profile-…`).
pub fn profile_id(profile: &str) -> String {
    let p = sanitize(profile);
    if p.starts_with("Profile-") {
        format!("iam-{p}")
    } else {
        format!("iam-Profile-{p}")
    }
}

/// An IAM access token for `iam_id`, issued by `{base}/identity`. `extra` claims are merged in.
/// Returns `(token, iat, exp)`.
pub fn access_token(
    host: &Host,
    base: &str,
    iam_id: &str,
    grant: &str,
    extra: Value,
) -> (String, i64, i64) {
    let iat = host.clock.now().unix_timestamp();
    let exp = iat + LIFETIME_SECS;
    let sub_type = if iam_id.starts_with("iam-Profile-") {
        "Profile"
    } else {
        "ServiceId"
    };
    let mut claims = json!({
        "iam_id": iam_id,
        "id": iam_id,
        "realmid": "iam",
        "sub": iam_id.trim_start_matches("iam-"),
        "sub_type": sub_type,
        "account": {"valid": true, "bss": crate::DEFAULT_ACCOUNT},
        "iat": iat,
        "exp": exp,
        "iss": format!("{base}/identity"),
        "grant_type": grant,
        "scope": "ibm openid",
        "client_id": "default",
    });
    if let (Some(c), Value::Object(e)) = (claims.as_object_mut(), extra) {
        c.extend(
            e.into_iter()
                .filter(|(_, v)| !v.is_null())
                .collect::<Map<_, _>>(),
        );
    }
    (sign(&claims), iat, exp)
}

/// The IAM signing key. It lives for the process.
fn signer() -> Option<&'static JwtSigner> {
    static SIGNER: OnceLock<Option<JwtSigner>> = OnceLock::new();
    SIGNER
        .get_or_init(|| JwtSigner::generate("mcle-iam"))
        .as_ref()
}

/// Signs IAM tokens: the IBM Terraform provider rejects `alg: none`.
pub fn sign(claims: &Value) -> String {
    match signer() {
        Some(s) => s.sign(claims),
        None => mcle_identity::issue_unsigned_jwt(claims),
    }
}

/// `false` only for a token that names [`signer`]'s key and that it did not sign.
pub fn accepts(token: &str) -> bool {
    signer().is_none_or(|k| k.accepts(token))
}
