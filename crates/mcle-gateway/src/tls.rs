//! Local CA and on-demand leaf certificates for HTTPS on the shared port.

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::crypto::ring::sign::any_supported_type;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use time::{Duration, OffsetDateTime};

/// A local certificate authority whose key persists in `dir` so clients can keep trusting it.
pub struct LocalCa {
    pub cert_pem: String,
    cert_der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
    pub dir: Option<PathBuf>,
}

fn ca_params() -> CertificateParams {
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "MCLE Local CA");
    dn.push(DnType::OrganizationName, "MCLE");
    p.distinguished_name = dn;
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    p.not_before = OffsetDateTime::UNIX_EPOCH + Duration::days(20_000);
    p.not_after = OffsetDateTime::UNIX_EPOCH + Duration::days(40_000);
    p
}

/// Default CA directory: `$MCLE_CA_DIR`, else `$XDG_DATA_HOME/mcle/ca`, else `~/.local/share/mcle/ca`.
pub fn default_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("MCLE_CA_DIR") {
        return Some(PathBuf::from(d));
    }
    if let Some(d) = std::env::var_os("XDG_DATA_HOME") {
        return Some(PathBuf::from(d).join("mcle").join("ca"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/mcle/ca"))
}

/// Replaces `path` in one step: instances share a CA directory, and their clients must never
/// read half a file. `private` creates the file readable by its owner only.
fn replace(path: &Path, data: &str, private: bool) -> std::io::Result<()> {
    use std::io::Write;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let staged = PathBuf::from(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if private {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    options
        .open(&staged)
        .and_then(|mut f| f.write_all(data.as_bytes()))
        .and_then(|()| std::fs::rename(&staged, path))
        .inspect_err(|_| {
            std::fs::remove_file(&staged).ok();
        })
}

/// Held while the CA is read or created, so that instances starting at once agree on one CA.
/// `None` where the directory is read-only or its filesystem has no locks.
fn lock(dir: &Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("ca.lock"))
        .ok()?;
    file.lock().ok()?;
    Some(file)
}

impl LocalCa {
    /// Loads the CA from `dir`, creating it there if absent. With `dir: None`, or if the
    /// directory cannot be written, the CA is ephemeral (valid for this process only).
    pub fn load_or_create(dir: Option<&Path>) -> Result<Self, String> {
        if let Some(d) = dir {
            match Self::from_dir(d) {
                Ok(ca) => return Ok(ca),
                Err(e) => tracing::warn!(dir = %d.display(), error = %e, "using an ephemeral CA"),
            }
        }
        let key = KeyPair::generate().map_err(|e| e.to_string())?;
        Self::build(key, None)
    }

    fn from_dir(dir: &Path) -> Result<Self, String> {
        let (cert_path, key_path) = (dir.join("ca.pem"), dir.join("ca.key"));
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let _lock = lock(dir);
        if key_path.exists() && cert_path.exists() {
            let key_pem = std::fs::read_to_string(&key_path).map_err(|e| e.to_string())?;
            let key = KeyPair::from_pem(&key_pem).map_err(|e| e.to_string())?;
            let cert_pem = std::fs::read_to_string(&cert_path).map_err(|e| e.to_string())?;
            let cert_der =
                CertificateDer::from_pem_slice(cert_pem.as_bytes()).map_err(|e| e.to_string())?;
            return Ok(LocalCa {
                cert_pem,
                cert_der,
                issuer: Issuer::new(ca_params(), key),
                dir: Some(dir.to_path_buf()),
            });
        }
        let key = KeyPair::generate().map_err(|e| e.to_string())?;
        replace(&key_path, &key.serialize_pem(), true).map_err(|e| e.to_string())?;
        let ca = Self::build(key, Some(dir.to_path_buf()))?;
        replace(&cert_path, &ca.cert_pem, false).map_err(|e| e.to_string())?;
        Ok(ca)
    }

    fn build(key: KeyPair, dir: Option<PathBuf>) -> Result<Self, String> {
        let cert = ca_params().self_signed(&key).map_err(|e| e.to_string())?;
        Ok(LocalCa {
            cert_pem: cert.pem(),
            cert_der: cert.der().clone(),
            issuer: Issuer::new(ca_params(), key),
            dir,
        })
    }

    /// Issues a leaf for `names` (DNS names or IP addresses).
    pub fn leaf(&self, names: Vec<String>) -> Result<CertifiedKey, String> {
        let mut p = CertificateParams::new(names.clone()).map_err(|e| e.to_string())?;
        p.distinguished_name.push(
            DnType::CommonName,
            names.first().cloned().unwrap_or_default(),
        );
        // Strict verifiers (Python 3.13+ default) require AKI on leaves.
        p.use_authority_key_identifier_extension = true;
        p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let now = OffsetDateTime::now_utc();
        p.not_before = now - Duration::days(1);
        p.not_after = now + Duration::days(397);
        let key = KeyPair::generate().map_err(|e| e.to_string())?;
        let cert = p.signed_by(&key, &self.issuer).map_err(|e| e.to_string())?;
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let signer = any_supported_type(&der).map_err(|e| e.to_string())?;
        Ok(CertifiedKey::new(
            vec![cert.der().clone(), self.cert_der.clone()],
            signer,
        ))
    }

    /// Writes a trust bundle (existing roots from `system_bundle` + this CA) into
    /// `dir` and returns its path. Used so child processes trust MCLE without losing
    /// the roots they already had.
    pub fn write_bundle(
        &self,
        dir: &Path,
        system_bundle: Option<&Path>,
    ) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let mut out = String::new();
        if let Some(s) = system_bundle.and_then(|p| std::fs::read_to_string(p).ok()) {
            out.push_str(&s.replace(&self.cert_pem, ""));
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
        out.push_str(&self.cert_pem);
        let path = dir.join("bundle.pem");
        replace(&path, &out, false)?;
        replace(&dir.join("ca.pem"), &self.cert_pem, false)?;
        Ok(path)
    }
}

/// The trust bundle a process currently uses: `SSL_CERT_FILE`, else the first common
/// system location that exists.
pub fn system_bundle() -> Option<PathBuf> {
    if let Some(f) = std::env::var_os("SSL_CERT_FILE")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        return Some(f);
    }
    [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
        "/etc/ssl/ca-bundle.pem",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

/// Serves a leaf per SNI name, issued on first use and cached.
#[derive(Debug)]
struct SniResolver {
    ca: Arc<LocalCa>,
    extra: Vec<String>,
    cache: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl std::fmt::Debug for LocalCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalCa").field("dir", &self.dir).finish()
    }
}

impl ResolvesServerCert for SniResolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello
            .server_name()
            .unwrap_or("localhost")
            .to_ascii_lowercase();
        let mut cache = self.cache.lock().ok()?;
        if let Some(k) = cache.get(&name) {
            return Some(k.clone());
        }
        let mut names = vec![
            name.clone(),
            "localhost".into(),
            "127.0.0.1".into(),
            "::1".into(),
        ];
        names.extend(self.extra.iter().cloned());
        names.dedup();
        let key = Arc::new(self.ca.leaf(names).ok()?);
        cache.insert(name, key.clone());
        Some(key)
    }
}

/// rustls server config issuing certificates from `ca`. `extra_hosts` are added to
/// every leaf (e.g. a CI service alias used without SNI).
pub fn server_config(
    ca: Arc<LocalCa>,
    extra_hosts: Vec<String>,
) -> Result<Arc<rustls::ServerConfig>, String> {
    let resolver = SniResolver {
        ca,
        extra: extra_hosts,
        cache: Mutex::new(HashMap::new()),
    };
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_no_client_auth()
    .with_cert_resolver(Arc::new(resolver));
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_is_never_read_half_written() {
        let dir = std::env::temp_dir().join(format!("mcle-bundle-{}", std::process::id()));
        let ca = LocalCa::load_or_create(None).unwrap();
        let roots = dir.join("roots.pem");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&roots, "# root\n".repeat(50_000)).unwrap();
        let path = ca.write_bundle(&dir, Some(&roots)).unwrap();
        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                for _ in 0..50 {
                    ca.write_bundle(&dir, Some(&roots)).unwrap();
                }
            });
            while !writer.is_finished() {
                assert!(std::fs::read_to_string(&path)
                    .unwrap()
                    .ends_with(&ca.cert_pem));
            }
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn instances_starting_at_once_share_one_ca() {
        for round in 0..20 {
            let dir =
                std::env::temp_dir().join(format!("mcle-race-{}-{round}", std::process::id()));
            let barrier = std::sync::Barrier::new(8);
            let certs: Vec<String> = std::thread::scope(|s| {
                let starts: Vec<_> = (0..8)
                    .map(|_| {
                        s.spawn(|| {
                            barrier.wait();
                            LocalCa::load_or_create(Some(&dir)).unwrap().cert_pem
                        })
                    })
                    .collect();
                starts.into_iter().map(|t| t.join().unwrap()).collect()
            });
            assert!(certs.iter().all(|c| c == &certs[0]), "round {round}");
            let key = std::fs::read_to_string(dir.join("ca.key")).unwrap();
            let pair = KeyPair::from_pem(&key).unwrap();
            let public = rcgen::PublicKeyData::der_bytes(&pair);
            let der = CertificateDer::from_pem_slice(certs[0].as_bytes()).unwrap();
            assert!(
                der.windows(public.len()).any(|w| w == public),
                "round {round}"
            );
            std::fs::remove_dir_all(dir).ok();
        }
    }

    #[test]
    fn ca_persists_across_loads() {
        let dir = std::env::temp_dir().join(format!("mcle-ca-{}", std::process::id()));
        let a = LocalCa::load_or_create(Some(&dir)).unwrap();
        let b = LocalCa::load_or_create(Some(&dir)).unwrap();
        assert_eq!(a.cert_pem, b.cert_pem);
        assert!(b
            .leaf(vec![
                "management.azure.localhost".into(),
                "127.0.0.1".into()
            ])
            .is_ok());
        let bundle = b.write_bundle(&dir, None).unwrap();
        assert_eq!(std::fs::read_to_string(bundle).unwrap(), b.cert_pem);
        std::fs::remove_dir_all(dir).ok();
    }
}
