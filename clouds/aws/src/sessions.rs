//! Temporary credentials issued by STS and IMDS, keyed by access key id.

use mcle_sdk::{Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;

pub const NS: &str = "aws-sts-sessions";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: String,
    /// ARN reported by GetCallerIdentity for these credentials.
    pub arn: String,
    pub user_id: String,
    pub account: String,
    /// RFC 3339, whole seconds.
    pub expiration: String,
    /// Inline session policy passed to AssumeRole.
    #[serde(default)]
    pub policy: Option<String>,
    /// Managed session policies passed to AssumeRole.
    #[serde(default)]
    pub policy_arns: Vec<String>,
    /// Session tags, which become `aws:PrincipalTag/<key>`.
    #[serde(default)]
    pub tags: Vec<(String, String)>,
    /// The only sandbox the credentials work in, where the issuer binds them to one.
    #[serde(default)]
    pub sandbox: Option<String>,
    /// The role ARN the session was asked for. A role of that name at another path is not it.
    #[serde(default)]
    pub role_arn: Option<String>,
    /// For a federation token, the user or root whose permissions it narrows.
    #[serde(default)]
    pub parent: Option<String>,
    /// When `GetSessionToken` checked an MFA code for these credentials, in Unix seconds.
    #[serde(default)]
    pub mfa_at: Option<i64>,
}

fn store(host: &Host) -> Store<Session> {
    Store::new(host.state.clone(), NS)
}

/// Mints and records credentials for `arn` valid for `duration_secs`.
pub fn mint(host: &Host, account: &str, arn: &str, user_id: &str, duration_secs: i64) -> Session {
    let ids = &host.ids;
    let upper = |n| ids.pick_alphabet(n, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567");
    let now = host.clock.now();
    let exp = (now + time::Duration::seconds(duration_secs))
        .replace_nanosecond(0)
        .unwrap_or(now);
    let s = Session {
        access_key_id: format!("ASIA{}", upper(16)),
        secret_access_key: ids.alnum(40),
        session_token: format!("IQoJb3JpZ2luX2VjE{}", ids.alnum(200)),
        arn: arn.to_string(),
        user_id: user_id.to_string(),
        account: account.to_string(),
        expiration: exp.format(&Rfc3339).unwrap_or_default(),
        policy: None,
        policy_arns: vec![],
        tags: vec![],
        sandbox: None,
        role_arn: None,
        parent: None,
        mfa_at: None,
    };
    save(host, &s);
    s
}

pub fn save(host: &Host, s: &Session) {
    let _ = store(host).put(&SandboxId::default(), &s.access_key_id, s);
}

pub fn lookup(host: &Host, access_key_id: &str) -> Option<Session> {
    store(host).get(&SandboxId::default(), access_key_id)
}
