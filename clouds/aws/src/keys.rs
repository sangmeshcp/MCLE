//! Long-term access keys created with `iam:CreateAccessKey`, keyed by access key id.

use mcle_sdk::{Host, SandboxId, Store};
use serde::{Deserialize, Serialize};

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
