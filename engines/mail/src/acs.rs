//! Sending domains that belong to no subscription as far as a sender can tell: a client of
//! the Azure data plane names only its endpoint and the sender address.

use crate::{Identity, MailEngine};
use mcle_sdk::{CloudId, SandboxId, Scope};
use serde_json::json;

/// The store scope of those domains.
pub fn scope() -> Scope {
    Scope::Ext {
        cloud: CloudId::AZURE,
        parts: vec!["communication".into()],
    }
}

pub fn add_domain(mail: &MailEngine, sb: &SandboxId, domain: &str, resource: &str) {
    mail.put_identity(
        sb,
        &scope(),
        &Identity {
            name: domain.to_string(),
            verified: true,
            attributes: json!({ "resource": resource }),
        },
    );
}

pub fn remove_domain(mail: &MailEngine, sb: &SandboxId, domain: &str) {
    mail.delete_identity(sb, &scope(), domain);
}
