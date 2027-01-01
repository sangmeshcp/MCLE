//! The objects a distribution keeps, until their TTL ends or an invalidation removes them.
//! They live in the emulator's state, so a reset clears them.

use super::http::{glob, Headers, Resp};
use base64::Engine as _;
use bytes::Bytes;
use mcle_sdk::{Host, SandboxId};
use serde_json::{json, Value};

const NS: &str = "cloudfront-edge-cache";
/// Larger objects are fetched from the origin every time.
const MAX_OBJECT: usize = 4 << 20;

pub(crate) struct Key<'a> {
    pub distribution: &'a str,
    pub behaviour: &'a str,
    pub method: &'a str,
    pub uri: &'a str,
    /// The values the cache policy puts in the key.
    pub query: &'a str,
    pub values: &'a str,
}

impl Key<'_> {
    fn name(&self) -> String {
        format!(
            "{}/{}",
            self.distribution,
            json!([
                self.behaviour,
                self.method,
                self.uri,
                self.query,
                self.values
            ])
        )
    }
}

/// The stored response and its age in seconds, while it is fresh.
pub(crate) fn get(host: &Host, sb: &SandboxId, key: &Key<'_>) -> Option<(Resp, u64)> {
    let entry = host.state.get(NS, sb, &key.name())?;
    let now = host.clock.now().unix_timestamp();
    if now >= entry["expires"].as_i64()? {
        return None;
    }
    let headers = entry["headers"]
        .as_array()?
        .iter()
        .filter_map(|p| Some((p[0].as_str()?.to_string(), p[1].as_str()?.to_string())))
        .collect();
    let resp = Resp {
        status: entry["status"].as_u64()? as u16,
        reason: None,
        headers: Headers(headers),
        body: Bytes::from(
            base64::engine::general_purpose::STANDARD
                .decode(entry["body"].as_str()?)
                .ok()?,
        ),
    };
    Some((resp, (now - entry["stored"].as_i64()?).max(0) as u64))
}

pub(crate) fn put(host: &Host, sb: &SandboxId, key: &Key<'_>, resp: &Resp, ttl: u64) {
    if ttl == 0 || resp.body.len() > MAX_OBJECT {
        return;
    }
    let now = host.clock.now().unix_timestamp();
    let headers: Vec<Value> = resp.headers.0.iter().map(|(k, v)| json!([k, v])).collect();
    let uri = if key.query.is_empty() {
        key.uri.to_string()
    } else {
        format!("{}?{}", key.uri, key.query)
    };
    host.state.put(
        NS,
        sb,
        &key.name(),
        json!({
            "uri": uri,
            "stored": now,
            "expires": now.saturating_add(i64::try_from(ttl).unwrap_or(i64::MAX)),
            "status": resp.status,
            "headers": headers,
            "body": base64::engine::general_purpose::STANDARD.encode(&resp.body),
        }),
    );
}

/// Drops what the invalidation paths name; `*` ends a path that covers several objects.
pub(crate) fn invalidate(host: &Host, sb: &SandboxId, distribution: &str, paths: &[String]) {
    for (name, entry) in host.state.list(NS, sb, &format!("{distribution}/")) {
        let uri = entry["uri"].as_str().unwrap_or_default();
        let path = uri.split('?').next().unwrap_or_default();
        let named = paths.iter().any(|p| {
            let p = if p.starts_with('/') {
                p.clone()
            } else {
                format!("/{p}")
            };
            match p.strip_suffix('*') {
                Some(prefix) => uri.starts_with(prefix),
                None => glob(&p, if p.contains('?') { uri } else { path }),
            }
        });
        if named {
            host.state.delete(NS, sb, &name);
        }
    }
}

/// How long a response may be kept under the behaviour's TTLs.
pub(crate) fn ttl(resp: &Resp, min: u64, default: u64, max: u64, now: i64) -> u64 {
    let control = resp
        .headers
        .all("cache-control")
        .collect::<Vec<_>>()
        .join(",")
        .to_ascii_lowercase();
    let directive = |name: &str| {
        control.split(',').find_map(|d| {
            d.trim()
                .strip_prefix(name)
                .and_then(|v| v.strip_prefix('='))
                .and_then(|v| v.trim().parse::<u64>().ok())
        })
    };
    let refused = control
        .split(',')
        .any(|d| matches!(d.trim(), "no-cache" | "no-store" | "private"));
    if refused {
        return min;
    }
    if let Some(age) = directive("s-maxage").or_else(|| directive("max-age")) {
        return age.clamp(min, max);
    }
    let expires = resp.headers.get("expires").and_then(|v| {
        time::OffsetDateTime::parse(v, &time::format_description::well_known::Rfc2822).ok()
    });
    match expires {
        Some(at) => u64::try_from(at.unix_timestamp() - now)
            .unwrap_or(0)
            .clamp(min, max),
        None => default,
    }
}
