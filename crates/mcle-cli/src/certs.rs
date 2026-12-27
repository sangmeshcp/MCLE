//! What a child process needs to trust a CA that is not in the system's store.

use std::path::{Path, PathBuf};

/// The variables that Node, Python requests, botocore, Go, curl, gRPC, httplib2 and the cloud
/// CLIs read their trusted roots from. `bundle` must hold the usual roots as well as the CA.
pub fn certificate_env(ca: &Path, bundle: &Path) -> Vec<(&'static str, String)> {
    let bundle = bundle.display().to_string();
    let mut env = vec![("NODE_EXTRA_CA_CERTS", ca.display().to_string())];
    env.extend(
        [
            "SSL_CERT_FILE",
            "REQUESTS_CA_BUNDLE",
            "CURL_CA_BUNDLE",
            "AWS_CA_BUNDLE",
            "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
            "HTTPLIB2_CA_CERTS",
            "CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE",
            "OCI_CLI_CERT_BUNDLE",
        ]
        .map(|name| (name, bundle.clone())),
    );
    env
}

/// What MCLE itself writes into a [`CertificateDir`]. The CA key is never among them.
const WRITTEN: [&str; 4] = ["bundle.pem", "ca.pem", "oci-config", "oci-api-key.pem"];

/// A directory of our own, readable by this user only and removed when dropped.
pub struct CertificateDir(pub PathBuf);

impl CertificateDir {
    pub fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("mcle-certs-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for CertificateDir {
    fn drop(&mut self) {
        for file in WRITTEN {
            std::fs::remove_file(self.0.join(file)).ok();
        }
        std::fs::remove_dir(&self.0).ok();
    }
}
