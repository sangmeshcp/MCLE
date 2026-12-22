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
