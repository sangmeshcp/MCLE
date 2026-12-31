//! The storage account keys that have been handed out, for the signature check.

use mcle_sdk::{Host, SandboxId, Store};

fn store(host: &Host) -> Store<Vec<String>> {
    Store::new(host.state.clone(), "azure-storage-account-keys")
}

pub fn record(host: &Host, sb: &SandboxId, account: &str, keys: &[String]) {
    if !mcle_identity::verify::enabled() {
        return;
    }
    let account = account.to_ascii_lowercase();
    let keys = keys.to_vec();
    if store(host).get(sb, &account).as_ref() != Some(&keys) {
        let _ = store(host).put(sb, &account, &keys);
    }
}

pub fn lookup(host: &Host, sb: &SandboxId, account: &str) -> Vec<String> {
    store(host)
        .get(sb, &account.to_ascii_lowercase())
        .unwrap_or_default()
}
