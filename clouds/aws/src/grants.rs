//! KMS grants. The KMS facade keeps them and IAM reads them: a grant lets its grantee use the
//! key for the listed operations without a policy that says so.

use mcle_sdk::{Host, SandboxId, Store};
use serde_json::Value;

pub const NS: &str = "kms-grants";

pub fn store(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), NS)
}

/// The role behind an assumed-role session ARN.
fn role_of(arn: &str) -> Option<String> {
    let (head, session) = arn.split_once(":assumed-role/")?;
    let account = head.rsplit(':').next()?;
    Some(format!(
        "arn:aws:iam::{account}:role/{}",
        session.split('/').next()?
    ))
}

/// Whether `principal` is named by `field` of a grant, itself or through its role.
fn named(grant: &Value, field: &str, principal: &str) -> bool {
    grant[field]
        .as_str()
        .is_some_and(|g| g == principal || role_of(principal).is_some_and(|r| r == g))
}

/// Whether a grant on the key lets `principal` perform `action`.
pub fn allows(host: &Host, sb: &SandboxId, key_arn: &str, principal: &str, action: &str) -> bool {
    let Some(operation) = action.strip_prefix("kms:") else {
        return false;
    };
    store(host)
        .list(sb, &format!("{key_arn}/"))
        .iter()
        .any(|(_, g)| {
            let listed = g["Operations"]
                .as_array()
                .is_some_and(|a| a.iter().any(|o| o == operation));
            let retiring = operation == "RetireGrant" && named(g, "RetiringPrincipal", principal);
            (named(g, "GranteePrincipal", principal) && listed) || retiring
        })
}
