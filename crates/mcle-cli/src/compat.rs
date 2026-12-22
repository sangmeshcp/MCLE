//! `--compat`: the few surfaces another emulator's clients expect beyond the cloud APIs.

use mcle_gateway::Plugins;
use mcle_sdk::CloudId;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Compat {
    Localstack,
}

impl Compat {
    /// The port `start` listens on when none is given.
    pub fn port(self) -> u16 {
        match self {
            Compat::Localstack => 4566,
        }
    }
}

/// Fixed responses the gateway serves for `compat`.
pub fn static_json(compat: Option<Compat>, plugins: &Plugins) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    if let Some(Compat::Localstack) = compat {
        out.insert(
            "/_localstack/health".to_string(),
            localstack_health(plugins),
        );
    }
    out
}

/// LocalStack's health document: every installed AWS service under LocalStack's name for it.
fn localstack_health(plugins: &Plugins) -> Value {
    let services: Map<String, Value> = plugins
        .services
        .iter()
        .map(|s| s.manifest())
        .filter(|m| m.cloud == CloudId::AWS)
        .filter_map(|m| match m.name {
            // Data-plane surfaces LocalStack does not list as services.
            "httpendpoints" | "imds" => None,
            "applicationautoscaling" => Some("application-autoscaling"),
            n => Some(n),
        })
        .map(|n| (n.to_string(), json!("available")))
        .collect();
    json!({
        "services": services,
        "edition": "community",
        "version": env!("CARGO_PKG_VERSION"),
    })
}
