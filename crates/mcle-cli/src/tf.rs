//! `mcle tf`: Terraform against the emulator with unmodified provider blocks.
//!
//! Providers ignore most endpoint variables, so the child gets `HTTPS_PROXY` pointing at a
//! CONNECT proxy here. Tunnels to cloud hosts (the adapters' host rules) end at the emulator,
//! which serves TLS for any SNI; every other tunnel (registry, provider downloads) goes out
//! through the proxy the caller already had, or directly.

use base64::Engine;
use mcle_gateway::Gateway;
use mcle_sdk::traits::DetectionRule;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MAX_HEAD: usize = 16 * 1024;

#[derive(Clone)]
pub struct Upstream {
    addr: String,
    auth: Option<String>,
    no_proxy: Vec<String>,
}

impl Upstream {
    /// The proxy this process was told to use, before `mcle tf` replaces it for the child.
    pub fn from_env() -> Option<Self> {
        let var = |names: &[&str]| {
            names
                .iter()
                .find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
        };
        let url = var(&["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"])?;
        let parsed = Self::parse(&url, &var(&["NO_PROXY", "no_proxy"]).unwrap_or_default());
        if parsed.is_none() {
            eprintln!("mcle: ignoring proxy `{url}`: only http:// proxies are supported");
        }
        parsed
    }

    fn parse(url: &str, no_proxy: &str) -> Option<Self> {
        let rest = url.strip_prefix("http://").unwrap_or(url);
        if rest.contains("://") {
            return None;
        }
        let rest = rest.split('/').next().unwrap_or(rest);
        let (auth, addr) = match rest.rsplit_once('@') {
            Some((user, addr)) => (
                Some(base64::engine::general_purpose::STANDARD.encode(user)),
                addr,
            ),
            None => (None, rest),
        };
        let addr = if addr
            .rsplit_once(':')
            .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
        {
            addr.to_string()
        } else {
            format!("{addr}:80")
        };
        let no_proxy = no_proxy
            .split(',')
            .map(|s| s.trim().trim_start_matches('*').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        Some(Self {
            addr,
            auth,
            no_proxy,
        })
    }

    /// A tunnel to `target` through this proxy, its reply consumed.
    pub async fn connect(&self, target: &str) -> std::io::Result<TcpStream> {
        let mut s = self.request_tunnel(target).await?;
        let head = read_head(&mut s).await?;
        let status = String::from_utf8_lossy(&head);
        if status.split_whitespace().nth(1) != Some("200") {
            return Err(std::io::Error::other(
                "the upstream proxy refused the tunnel",
            ));
        }
        Ok(s)
    }

    async fn request_tunnel(&self, target: &str) -> std::io::Result<TcpStream> {
        let mut s = TcpStream::connect(&self.addr).await?;
        let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
        if let Some(a) = &self.auth {
            req.push_str(&format!("Proxy-Authorization: Basic {a}\r\n"));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes()).await?;
        Ok(s)
    }

    pub fn bypass(&self, host: &str) -> bool {
        self.no_proxy.iter().any(|p| {
            p == "*"
                || host == p.trim_start_matches('.')
                || host.ends_with(&format!(".{}", p.trim_start_matches('.')))
        })
    }
}

/// Whether a CONNECT to `host` belongs to an enabled cloud.
pub fn is_cloud_host(gw: &Gateway, host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    gw.adapters().iter().any(|a| {
        a.detection_rules().iter().any(|r| match r {
            DetectionRule::HostSuffix(s) => host.ends_with(s),
            DetectionRule::HostContains(s) => host.contains(s),
            _ => false,
        })
    })
}

pub async fn listen(
    gw: Arc<Gateway>,
    emulator: SocketAddr,
    upstream: Option<Upstream>,
) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            let (gw, up) = (gw.clone(), upstream.clone());
            tokio::spawn(async move {
                if let Err(e) = tunnel(conn, &gw, emulator, up.as_ref()).await {
                    tracing::debug!("tf proxy: {e}");
                }
            });
        }
    });
    Ok(addr)
}

pub async fn read_head(conn: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD || conn.read(&mut byte).await? == 0 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        head.push(byte[0]);
    }
    Ok(head)
}

async fn tunnel(
    mut conn: TcpStream,
    gw: &Gateway,
    emulator: SocketAddr,
    upstream: Option<&Upstream>,
) -> std::io::Result<()> {
    let head = read_head(&mut conn).await?;
    let text = String::from_utf8_lossy(&head);
    let target = match text.split_whitespace().collect::<Vec<_>>()[..] {
        ["CONNECT", target, ..] => target.to_string(),
        _ => {
            conn.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
                .await?;
            return Ok(());
        }
    };
    let host = target
        .rsplit_once(':')
        .map_or(target.as_str(), |(h, _)| h)
        .trim_matches(['[', ']']);
    let mut remote = if is_cloud_host(gw, host) {
        let s = TcpStream::connect(emulator).await?;
        conn.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await?;
        s
    } else if let Some(up) = upstream.filter(|u| !u.bypass(host)) {
        // The proxy's reply is the client's.
        up.request_tunnel(&target).await?
    } else {
        match TcpStream::connect(&target).await {
            Ok(s) => {
                conn.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await?;
                s
            }
            Err(e) => {
                conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await?;
                return Err(e);
            }
        }
    };
    tokio::io::copy_bidirectional(&mut conn, &mut remote).await?;
    Ok(())
}

/// Provider settings that have no equivalent in the adapters' SDK variables.
pub fn provider_env(gw: &Gateway, state_dir: &Path) -> Vec<(String, String)> {
    let base = gw.host().config().public_base_url;
    let adapter_env: Vec<(String, String)> =
        gw.adapters().iter().flat_map(|a| a.env(&base)).collect();
    let get = |k: &str| {
        adapter_env
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    let mut out = Vec::new();
    let mut set = |k: &str, v: String| out.push((k.to_string(), v));
    let clouds: Vec<String> = gw
        .adapters()
        .iter()
        .map(|a| a.cloud().to_string())
        .collect();
    let has = |c: &str| clouds.iter().any(|x| x == c);
    if has("azure") {
        set("ARM_CLIENT_ID", get("AZURE_CLIENT_ID").unwrap_or_default());
        set("ARM_CLIENT_SECRET", "mcle".into());
        set("ARM_TENANT_ID", get("AZURE_TENANT_ID").unwrap_or_default());
        set(
            "ARM_SUBSCRIPTION_ID",
            get("AZURE_SUBSCRIPTION_ID").unwrap_or_default(),
        );
        set("ARM_RESOURCE_PROVIDER_REGISTRATIONS", "none".into());
    }
    if has("gcp") {
        set("GOOGLE_OAUTH_ACCESS_TOKEN", "mcle".into());
        set(
            "GOOGLE_PROJECT",
            get("GOOGLE_CLOUD_PROJECT").unwrap_or_default(),
        );
        set("GOOGLE_REGION", "us-central1".into());
        set("GOOGLE_ZONE", "us-central1-a".into());
    }
    if has("ibm") {
        set("IC_API_KEY", "mcle".into());
        set("IC_REGION", "us-south".into());
    }
    if has("oci") {
        let region = get("OCI_REGION").unwrap_or_default();
        match oci_config(state_dir, &get("OCI_TENANCY").unwrap_or_default(), &region) {
            Ok(p) => {
                set("OCI_CONFIG_FILE", p.display().to_string());
                set("OCI_REGION", region);
            }
            Err(e) => eprintln!("mcle: no OCI config for terraform: {e}"),
        }
    }
    out
}

// The emulator reads OCI request signatures without checking them, so any key will do.
fn oci_config(dir: &Path, tenancy: &str, region: &str) -> std::io::Result<std::path::PathBuf> {
    use rsa::pkcs8::{EncodePrivateKey, LineEnding};
    use rsa::{Generate, PrivateKey};
    std::fs::create_dir_all(dir)?;
    let key = dir.join("oci-api-key.pem");
    if !key.exists() {
        let pem = PrivateKey::generate()
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(std::io::Error::other)?;
        std::fs::write(&key, pem.as_bytes())?;
    }
    let cfg = dir.join("oci-config");
    std::fs::write(
        &cfg,
        format!(
            "[DEFAULT]\ntenancy={tenancy}\nuser=ocid1.user.oc1..mcle\n\
             fingerprint=00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff\n\
             key_file={}\nregion={region}\n",
            key.display()
        ),
    )?;
    Ok(cfg)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::Upstream;

    #[test]
    fn parses_upstream_proxies() {
        let u = Upstream::parse(
            "http://user:pw@proxy.internal:3128/",
            "localhost,.corp, *.example.com",
        )
        .unwrap();
        assert_eq!(u.addr, "proxy.internal:3128");
        assert_eq!(u.auth.as_deref(), Some("dXNlcjpwdw=="));
        assert!(u.bypass("localhost") && u.bypass("a.corp") && u.bypass("x.example.com"));
        assert!(!u.bypass("registry.terraform.io") && !u.bypass("notcorp"));
        assert_eq!(
            Upstream::parse("proxy:8080", "").unwrap().addr,
            "proxy:8080"
        );
        assert_eq!(
            Upstream::parse("http://proxy", "").unwrap().addr,
            "proxy:80"
        );
        assert!(Upstream::parse("socks5://proxy:1080", "").is_none());
    }
}
