//! Google services whose data plane is a real emulator: finding its server, and naming what a
//! sandbox holds there so that sandboxes never meet.

use mcle_engine_dbserver::{DbServers, Endpoint, Engine, Spec};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, Host};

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
