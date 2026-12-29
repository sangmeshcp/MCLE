//! Long-term access keys created with `iam:CreateAccessKey`, keyed by access key id.

use mcle_sdk::{Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;

pub const NS: &str = "aws-access-keys";
/// Principal claim holding the status of a long-term key.
pub const STATUS_CLAIM: &str = "key_status";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AccessKey {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub user_name: String,
    /// ARN of the owning IAM user.
    pub arn: String,
    pub user_id: String,
    pub account: String,
    pub status: String,
    /// RFC 3339.
    pub create_date: String,
}

/// The last request an access key signed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastUse {
    /// RFC 3339, to the minute.
    pub date: String,
    pub service: String,
    pub region: String,
}

fn uses(host: &Host) -> Store<LastUse> {
    Store::new(host.state.clone(), "aws-access-key-use")
}

pub fn record_use(host: &Host, access_key_id: &str, service: &str, region: &str) {
    let now = host.clock.now();
    let at = now.replace_second(0).and_then(|t| t.replace_nanosecond(0));
    let used = LastUse {
        date: at.unwrap_or(now).format(&Rfc3339).unwrap_or_default(),
        service: service.to_string(),
        region: region.to_string(),
    };
    // Written only when it changes, so a busy key costs a read per request.
    if last_use(host, access_key_id).as_ref() != Some(&used) {
        let _ = uses(host).put(&SandboxId::default(), access_key_id, &used);
    }
}

pub fn last_use(host: &Host, access_key_id: &str) -> Option<LastUse> {
    uses(host).get(&SandboxId::default(), access_key_id)
}

fn store(host: &Host) -> Store<AccessKey> {
    Store::new(host.state.clone(), NS)
}

pub fn put(host: &Host, key: &AccessKey) {
    let _ = store(host).put(&SandboxId::default(), &key.access_key_id, key);
}

pub fn lookup(host: &Host, access_key_id: &str) -> Option<AccessKey> {
    store(host).get(&SandboxId::default(), access_key_id)
}

pub fn delete(host: &Host, access_key_id: &str) -> Option<AccessKey> {
    uses(host).delete(&SandboxId::default(), access_key_id);
    store(host).delete(&SandboxId::default(), access_key_id)
}

pub fn for_user(host: &Host, account: &str, user_name: &str) -> Vec<AccessKey> {
    store(host)
        .list(&SandboxId::default(), "")
        .into_iter()
        .map(|(_, k)| k)
        .filter(|k| k.account == account && k.user_name == user_name)
        .collect()
}
