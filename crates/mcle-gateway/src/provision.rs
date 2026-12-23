use mcle_sdk::SandboxId;

/// Seeding for `POST /_mcle/seed` and `POST /_mcle/reset?init=1`, supplied by the host binary:
/// seed documents name cloud resources, which the gateway knows nothing about.
#[async_trait::async_trait]
pub trait Provisioner: Send + Sync + 'static {
    /// Applies a seed document (JSON or YAML text) to `sandbox`.
    async fn seed(&self, doc: &str, sandbox: &SandboxId) -> Result<(), String>;

    /// Re-runs the startup seed files and init hooks, for one sandbox or for everything.
    /// Returns the hooks it skipped.
    async fn init(&self, sandbox: Option<&SandboxId>) -> Result<Vec<String>, String>;
}

/// Host state outside the state store that snapshots carry, supplied by the host binary.
pub trait SnapshotHooks: Send + Sync + 'static {
    /// The `host` field of an exported snapshot.
    fn export(&self, gateway: &crate::Gateway) -> serde_json::Value;

    /// Applies the `host` field of an imported snapshot; null when it had none.
    fn restore(&self, gateway: &crate::Gateway, host: &serde_json::Value);
}
