//! Outbound web identity federation: whether an account may vend web identity tokens, and the
//! issuer they name. IAM turns it on; STS signs the tokens.

use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};

/// Issuers are kept in one place, so a verifier that sends no credentials finds them.
fn store(host: &Host) -> Store<Issuer> {
    Store::new(host.state.clone(), "aws-sts-federation")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Issuer {
    pub id: String,
    pub enabled: bool,
}

fn account_key(sb: &SandboxId, account: &str) -> String {
    format!("account/{sb}/{account}")
}

pub fn of(host: &Host, sb: &SandboxId, account: &str) -> Option<Issuer> {
    store(host).get(&SandboxId::default(), &account_key(sb, account))
}

/// Turns the feature on or off, keeping the account's issuer.
pub fn set(
    host: &Host,
    sb: &SandboxId,
    account: &str,
    enabled: bool,
) -> Result<Issuer, CloudError> {
    let issuer = Issuer {
        id: of(host, sb, account).map_or_else(|| host.ids.uuid().to_string(), |i| i.id),
        enabled,
    };
    let s = store(host);
    let global = SandboxId::default();
    s.put(&global, &account_key(sb, account), &issuer)?;
    s.put(&global, &format!("issuer/{}", issuer.id), &issuer)?;
    Ok(issuer)
}

pub fn exists(host: &Host, id: &str) -> bool {
    store(host)
        .get(&SandboxId::default(), &format!("issuer/{id}"))
        .is_some()
}

pub fn url(base: &str, id: &str) -> String {
    format!("{}/sts-issuers/{id}", base.trim_end_matches('/'))
}

/// The key the issuer's tokens are signed with.
pub fn signer_name(id: &str) -> String {
    format!("sts-issuer/{id}")
}
