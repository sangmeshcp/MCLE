//! Where HTTP proxy integrations and JWT issuers may send requests. Nothing leaves the machine:
//! the host must be a loopback address, a `localhost` name or one of MCLE's own endpoints, and
//! the address to connect to is always a loopback one chosen here, never a resolved name.

use std::net::{IpAddr, Ipv4Addr};

#[derive(Debug)]
pub struct Target {
    pub dial: IpAddr,
    pub port: u16,
    /// `Host` the server sees.
    pub authority: String,
    pub path: String,
    pub query: String,
}

fn split_authority(a: &str) -> Option<(&str, Option<u16>)> {
    if let Some(rest) = a.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        return match after {
            "" => Some((h, None)),
            _ => Some((h, Some(after.strip_prefix(':')?.parse().ok()?))),
        };
    }
    match a.rsplit_once(':') {
        Some((h, p)) => Some((h, Some(p.parse().ok()?))),
        None => Some((a, None)),
    }
}

/// MCLE's public host name and port.
fn own(public_base: &str) -> (String, u16) {
    let rest = public_base
        .split_once("://")
        .map_or(public_base, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or(rest);
    let (h, p) = split_authority(authority).unwrap_or((authority, None));
    (h.to_ascii_lowercase(), p.unwrap_or(80))
}

/// A name MCLE answers for itself: an invoke URL, function URL or load balancer.
fn is_own_endpoint(name: &str) -> bool {
    crate::apigw::api_host(name).is_some()
        || (name.contains(".lambda-url.") && name.ends_with(".on.aws"))
        || name.ends_with(".elb.amazonaws.com")
}

/// Parses and checks `url`; the error says why it is not allowed.
pub fn target(url: &str, public_base: &str) -> Result<Target, String> {
    let refused = |why: &str| {
        format!("{url} is not allowed: {why}. MCLE only sends requests to loopback addresses, localhost names and its own endpoints")
    };
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| refused("it is not an absolute URL"))?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(refused("only http and https are supported"));
    }
    let rest = rest.split('#').next().unwrap_or_default();
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains(['@', '\\', '%']) {
        return Err(refused(
            "user information and escapes are not accepted in the host",
        ));
    }
    let (name, port) =
        split_authority(authority).ok_or_else(|| refused("the host or port is malformed"))?;
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name).to_string();
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (own_name, own_port) = own(public_base);
    let loopback = Ipv4Addr::LOCALHOST.into();
    let (dial, port, mine) = if let Ok(ip) = name.parse::<IpAddr>() {
        if !ip.is_loopback() {
            return Err(refused("the address is not a loopback address"));
        }
        let port = port.unwrap_or(default_port);
        (ip, port, port == own_port)
    } else if is_own_endpoint(&name) {
        (loopback, own_port, true)
    } else if name == "localhost" || name.ends_with(".localhost") || name == own_name {
        let port = port.unwrap_or(default_port);
        let mine = port == own_port;
        if name == own_name && !mine && name != "localhost" {
            return Err(refused("the port is not MCLE's"));
        }
        (loopback, port, mine)
    } else {
        return Err(refused("the host is neither loopback nor MCLE"));
    };
    // MCLE serves TLS and plain HTTP on one port; other loopback TLS servers are not reachable.
    if scheme == "https" && !mine {
        return Err(refused("https is only supported for MCLE's own endpoints"));
    }
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    Ok(Target {
        dial,
        port,
        authority: authority.to_string(),
        path: if path.is_empty() {
            "/".into()
        } else {
            path.into()
        },
        query: query.into(),
    })
}

impl Target {
    pub fn push_path(&mut self, more: &str) {
        let more = more.trim_start_matches('/');
        if !more.is_empty() {
            self.path = format!("{}/{more}", self.path.trim_end_matches('/'));
        }
    }

    pub fn push_query(&mut self, more: &str) {
        if !more.is_empty() {
            if !self.query.is_empty() {
                self.query.push('&');
            }
            self.query.push_str(more);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::target;

    const BASE: &str = "http://localhost:4700";

    #[test]
    fn loopback_and_own_endpoints_only() {
        for ok in [
            "http://127.0.0.1:9000/a?b=1",
            "http://127.8.8.8/",
            "http://[::1]:9000/",
            "http://localhost:9000",
            "http://api.localhost:9000/x",
            "https://localhost:4700/x",
            "https://abc.execute-api.us-east-1.amazonaws.com/x",
            "http://x.lambda-url.us-east-1.on.aws/",
        ] {
            assert!(target(ok, BASE).is_ok(), "{ok}");
        }
        for bad in [
            "http://example.com/",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.1/",
            "http://0.0.0.0:4700/",
            "http://[::ffff:127.0.0.1]/",
            "http://2130706433/",
            "http://localhost.example.com/",
            "http://localhost@example.com/",
            "http://127.0.0.1.nip.io/",
            "https://localhost:9000/",
            "ftp://localhost/",
            "localhost:80/",
            "http://s3.amazonaws.com/",
        ] {
            assert!(target(bad, BASE).is_err(), "{bad}");
        }
    }

    #[test]
    fn public_host_is_dialled_on_loopback() {
        let t = target("http://mcle:4700/q", "http://mcle:4700").unwrap();
        assert_eq!(
            (t.dial.to_string(), t.port, t.path.as_str()),
            ("127.0.0.1".to_string(), 4700, "/q")
        );
        assert!(target("http://mcle:22/", "http://mcle:4700").is_err());
    }
}
