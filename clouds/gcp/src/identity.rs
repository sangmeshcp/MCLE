//! Service accounts, their keys and workload identity pools, as the token endpoints and the IAM
//! evaluator see them. The IAM service writes these stores.

use crate::cel;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use mcle_sdk::{Host, SandboxId, Store};
use serde_json::{json, Map, Value};
use time::format_description::well_known::Rfc3339;

/// Live accounts, keyed `{project}/{email}`.
pub fn accounts(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), "gcp-service-accounts")
}

/// Deleted accounts that can still be restored, keyed by unique id:
/// `{"account", "deletedAt"}`.
pub fn deleted_accounts(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), "gcp-service-accounts-deleted")
}

/// Keys, keyed `{unique account id}/{key id}`. A deleted key stays as `{"deleted": true}`.
pub fn keys(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), "gcp-service-account-keys")
}

/// Workload identity pools and their providers, keyed by resource name.
/// Active Cloud Storage HMAC keys: access id to service account email. A request names its
/// key before its sandbox is known, so they are kept together.
pub fn hmac_keys(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), "gcp-hmac")
}

pub fn pools(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), "gcp-workload-identity")
}

/// How long a deleted service account can be restored.
pub const ACCOUNT_RETENTION: time::Duration = time::Duration::days(30);

/// Why a service account may not be used; `None` for one MCLE has no record against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    Disabled,
    Deleted,
}

fn named(account: &Value, id: &str) -> bool {
    account["email"] == id || account["uniqueId"] == id
}

fn live(host: &Host, sb: &SandboxId, id: &str) -> Option<Value> {
    accounts(host)
        .list(sb, "")
        .into_iter()
        .map(|(_, a)| a)
        .find(|a| named(a, id))
}

/// The stable unique id of the account `email`: IAM's `uniqueId` when it has one there,
/// otherwise 21 digits derived from the email.
pub fn unique_id(host: &Host, sb: &SandboxId, email: &str) -> String {
    live(host, sb, email)
        .and_then(|a| a["uniqueId"].as_str().map(str::to_string))
        .unwrap_or_else(|| format!("1{:020}", crate::fnv1a(email)))
}

pub fn blocked(host: &Host, sb: &SandboxId, id: &str) -> Option<Blocked> {
    if let Some(a) = live(host, sb, id) {
        return (a["disabled"] == true).then_some(Blocked::Disabled);
    }
    deleted_accounts(host)
        .list(sb, "")
        .iter()
        .any(|(_, d)| named(&d["account"], id))
        .then_some(Blocked::Deleted)
}

fn segment(token: &str, n: usize) -> Option<Value> {
    let part = token.split('.').nth(n)?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok()?).ok()
}

/// Judges the signed assertion of the account `email`: the account must be usable and, when the
/// assertion names a key MCLE has on record, that key must be enabled, current and the signer.
/// The error is the token endpoint's `error_description`.
pub fn check_assertion(
    host: &Host,
    sb: &SandboxId,
    email: &str,
    assertion: &str,
) -> Result<(), &'static str> {
    match blocked(host, sb, email) {
        Some(Blocked::Deleted) => return Err("Invalid grant: account not found"),
        Some(Blocked::Disabled) => return Err("Invalid grant: account disabled"),
        None => {}
    }
    let Some(account) = live(host, sb, email) else {
        return Ok(());
    };
    let header = segment(assertion, 0).unwrap_or_default();
    let Some(kid) = header["kid"].as_str() else {
        return Ok(());
    };
    let unique = account["uniqueId"].as_str().unwrap_or_default();
    let Some(key) = keys(host).get(sb, &format!("{unique}/{kid}")) else {
        return Ok(());
    };
    const BAD: &str = "Invalid JWT Signature.";
    if key["deleted"] == true || key["disabled"] == true {
        return Err(BAD);
    }
    let at = |f: &str| {
        key[f]
            .as_str()
            .and_then(|t| time::OffsetDateTime::parse(t, &Rfc3339).ok())
    };
    let now = host.clock.now();
    if at("validAfterTime").is_some_and(|t| now < t - time::Duration::minutes(5))
        || at("validBeforeTime").is_some_and(|t| now > t)
    {
        return Err(BAD);
    }
    let part = |f: &str| key[f].as_str().and_then(|v| URL_SAFE_NO_PAD.decode(v).ok());
    match (part("_n"), part("_e")) {
        (Some(n), Some(e)) if !mcle_identity::verify_rs256(assertion, &n, &e) => Err(BAD),
        _ => Ok(()),
    }
}

/// `(pool id, project segment)` of a name or principal under `…/workloadIdentityPools/{id}`.
fn pool_ref(path: &str) -> Option<(&str, &str)> {
    let after = path.split_once("projects/")?.1;
    let project = after.split('/').next()?;
    let pool = after.split_once("/workloadIdentityPools/")?.1;
    Some((pool.split('/').next()?, project))
}

/// The pool an audience or principal names. Audiences carry project numbers while MCLE records
/// the id the pool was created under, so the pool id decides and the project breaks ties.
fn find_pool(host: &Host, sb: &SandboxId, path: &str) -> Option<Value> {
    let (id, project) = pool_ref(path)?;
    let mut hits: Vec<Value> = pools(host)
        .list(sb, "projects/")
        .into_iter()
        .filter(|(name, _)| {
            !name.contains("/providers/")
                && !name.contains("/operations/")
                && name.rsplit('/').next() == Some(id)
        })
        .map(|(_, p)| p)
        .collect();
    let own = hits.iter().position(|p| {
        p["name"]
            .as_str()
            .and_then(pool_ref)
            .is_some_and(|(_, x)| x == project)
    });
    match own {
        Some(i) => Some(hits.swap_remove(i)),
        None => project
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| hits.pop())
            .flatten(),
    }
}

fn usable(resource: &Value) -> bool {
    resource["state"] == "ACTIVE" && resource["disabled"] != true
}

/// Whether the federated `principal` belongs to a pool that is disabled or deleted.
pub fn pool_blocks(host: &Host, sb: &SandboxId, principal: &str) -> bool {
    principal.starts_with("principal")
        && find_pool(host, sb, principal).is_some_and(|p| !usable(&p))
}

/// The claims and subject a token exchange with `audience` yields.
pub enum Exchange {
    /// No pool of that name is recorded: the caller's default applies.
    Unmodelled,
    Subject(String),
}

/// Applies the recorded pool and provider to a token exchange. The error is
/// `(oauth error code, description)`.
pub fn exchange(
    host: &Host,
    sb: &SandboxId,
    audience: &str,
    subject_token: &str,
) -> Result<Exchange, (&'static str, String)> {
    let Some(pool) = find_pool(host, sb, audience) else {
        return Ok(Exchange::Unmodelled);
    };
    let target = |m: &str| ("invalid_target", m.to_string());
    let grant = |m: String| ("invalid_grant", m);
    if !usable(&pool) {
        return Err(target("The workload identity pool is disabled or deleted."));
    }
    let provider_id = audience
        .split_once("/providers/")
        .map(|(_, p)| p)
        .unwrap_or_default();
    let name = format!(
        "{}/providers/{provider_id}",
        pool["name"].as_str().unwrap_or_default()
    );
    let Some(provider) = pools(host).get(sb, &name).filter(usable) else {
        return Err(target(
            "The workload identity provider does not exist, is disabled or is deleted.",
        ));
    };
    if provider.get("aws").is_some() {
        // The AWS subject token is a signed request only AWS can answer.
        return Ok(Exchange::Unmodelled);
    }
    let Some(oidc) = provider.get("oidc") else {
        return Err(target(
            "MCLE exchanges tokens only through OIDC and AWS providers.",
        ));
    };
    let now = host.clock.now().unix_timestamp();
    let issuer = oidc["issuerUri"].as_str().unwrap_or_default();
    let claims = match oidc["jwksJson"].as_str() {
        Some(jwks) => {
            let jwks: Value = serde_json::from_str(jwks)
                .map_err(|e| grant(format!("The provider's jwksJson is not JSON: {e}")))?;
            let trusted = Map::from_iter([(issuer.to_string(), jwks)]);
            mcle_identity::oidc::verify(&trusted, subject_token, now)
        }
        None => mcle_identity::federated_claims(subject_token, now),
    }
    .map_err(|e| grant(format!("The subject token is invalid: {e}")))?;
    let trimmed = |u: &str| u.trim_end_matches('/').to_string();
    if claims["iss"].as_str().map(trimmed) != Some(trimmed(issuer)) {
        return Err(grant(
            "The issuer of the token does not match the provider's issuerUri.".into(),
        ));
    }
    if claims["exp"].as_i64().is_some_and(|exp| exp < now) {
        return Err(grant("The subject token is expired.".into()));
    }
    let audiences: Vec<&str> = match &claims["aud"] {
        Value::String(a) => vec![a],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let allowed: Vec<&str> = oidc["allowedAudiences"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let canonical = |a: &str| a.trim_start_matches("https:").to_string();
    let fits = |a: &&str| {
        if allowed.is_empty() {
            canonical(a) == canonical(audience)
                || canonical(a) == format!("//iam.googleapis.com/{name}")
        } else {
            allowed.contains(a)
        }
    };
    if !audiences.iter().any(fits) {
        return Err(grant(
            "The audience in the token does not match the expected audience.".into(),
        ));
    }
    let vars = Map::from_iter([("assertion".to_string(), claims)]);
    let mut google = Map::new();
    let mut attribute = Map::new();
    for (key, expr) in provider["attributeMapping"]
        .as_object()
        .into_iter()
        .flatten()
    {
        let Some(v) = expr.as_str().and_then(|e| cel::value(e, &vars)) else {
            return Err(grant(format!(
                "MCLE cannot evaluate the attribute mapping for `{key}` on this token."
            )));
        };
        match key.split_once('.') {
            Some(("google", k)) => google.insert(k.to_string(), v),
            Some(("attribute", k)) => attribute.insert(k.to_string(), v),
            _ => None,
        };
    }
    let Some(subject) = google
        .get("subject")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Err(grant("The mapped google.subject is not a string.".into()));
    };
    if let Some(condition) = provider["attributeCondition"]
        .as_str()
        .filter(|c| !c.is_empty())
    {
        let mut vars = vars;
        vars.insert("google".into(), json!(google));
        vars.insert("attribute".into(), json!(attribute));
        if cel::value(condition, &vars) != Some(Value::Bool(true)) {
            return Err((
                "unauthorized_client",
                "The given credential is rejected by the attribute condition.".into(),
            ));
        }
    }
    Ok(Exchange::Subject(subject))
}
