//! Google services whose data plane is a real emulator: finding its server, and naming what a
//! sandbox holds there so that sandboxes never meet.

use mcle_engine_crud::CrudEngine;
use mcle_engine_dbserver::{DbServers, Endpoint, Engine, Spec};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, Host, OpInput, SandboxId};
use serde_json::Value;

/// A name no other instance, sandbox or earlier run of MCLE uses on the engine.
pub fn engine_id(host: &Host) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default();
    // `host.ids` alone repeats from one run to the next with the same seed.
    format!("m{:x}{}", nanos, host.ids.hex(4))
}

/// The error of a data operation when there is no engine to run it.
pub fn need_engine(what: &str, engine: Engine) -> CloudError {
    CloudError::new(
        ErrorKind::NotImplemented,
        format!(
            "MCLE: {what} data operations need an engine: start MCLE with `--sidecars docker` \
             (or MCLE_SIDECARS), or set MCLE_EXTERNAL_{}_URL to a running emulator",
            engine.name().to_ascii_uppercase()
        ),
    )
}

/// The engine's server for `key`, started on first use, or [`need_engine`].
pub async fn server(
    host: &Host,
    what: &str,
    key: &str,
    spec: &Spec,
) -> Result<Endpoint, CloudError> {
    DbServers::of(host)
        .ensure(key, spec)
        .await
        .map_err(CloudError::internal)?
        .ok_or_else(|| need_engine(what, spec.engine))
}

pub fn not_found(what: &str, name: &str) -> CloudError {
    CloudError::new(ErrorKind::NotFound, format!("{what} {name} was not found."))
}

pub fn exists(what: &str, name: &str) -> CloudError {
    CloudError::new(
        ErrorKind::AlreadyExists,
        format!("{what} {name} already exists."),
    )
}

/// Resources a facade keeps under their full names.
pub struct Records(pub CrudEngine);

impl Records {
    pub fn get(
        &self,
        sb: &SandboxId,
        kind: &str,
        what: &str,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.0
            .get(sb, kind, name)
            .ok_or_else(|| not_found(what, name))
    }

    pub fn insert(
        &self,
        sb: &SandboxId,
        kind: &str,
        what: &str,
        parent: &str,
        name: &str,
        body: Value,
    ) -> Result<Value, CloudError> {
        let target = CrudTarget {
            id: name.to_string(),
            name: name.rsplit('/').next().unwrap_or(name).to_string(),
            parent: parent.to_string(),
        };
        self.0
            .create(sb, kind, &target, body)?
            .map(|r| r.body)
            .ok_or_else(|| exists(what, name))
    }

    /// The records of `kind` directly under `parent`.
    pub fn children(&self, sb: &SandboxId, kind: &str, parent: &str) -> Vec<CrudRecord> {
        let mut found = self.0.list(sb, kind, parent);
        found.retain(|r| r.parent == parent);
        found
    }
}

/// The fields an update mask names, in the lower camel case of JSON.
pub fn update_mask(input: &OpInput) -> Vec<String> {
    let sent = input
        .query("updateMask")
        .or_else(|| input.query("update_mask"))
        .or_else(|| input.body["updateMask"].as_str())
        .or_else(|| input.body["fieldMask"].as_str())
        .unwrap_or_default();
    sent.split(',')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut out = String::new();
            let mut upper = false;
            for c in p.chars() {
                if c == '_' {
                    upper = true;
                } else {
                    out.push(if upper { c.to_ascii_uppercase() } else { c });
                    upper = false;
                }
            }
            out
        })
        .collect()
}
