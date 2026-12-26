//! What the OpenSearch Service control plane, its domain endpoints and IAM share: where a
//! domain's record is kept, what its endpoint is called and which resource a request is judged on.

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::SandboxId;

/// CrudEngine type of domain records, keyed `{account}/{region}/{name}`.
pub const DOMAIN: &str = "opensearch-domain";
/// Manifest name of the facade serving domain endpoints.
pub const DATA_SERVICE: &str = "opensearchdata";
/// Path prefix the adapter moves a domain endpoint under: `{PREFIX}{region}/{domain}/...`.
pub const PREFIX: &str = "/_aws-es/";

/// `(domain, region)` when the host is a domain endpoint:
/// `search-<domain>-<id>.<region>.es.amazonaws.com`, `vpc-...`, or the same under `.localhost`.
pub fn domain_host(host: &str) -> Option<(String, String)> {
    let name = host
        .rsplit_once(':')
        .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
        .map_or(host, |(n, _)| n)
        .to_ascii_lowercase();
    let rest = name
        .strip_suffix(".es.amazonaws.com")
        .or_else(|| name.strip_suffix(".es.localhost"))?;
    let (label, region) = rest.split_once('.')?;
    let label = label
        .strip_prefix("search-")
        .or_else(|| label.strip_prefix("vpc-"))?;
    let (domain, _) = label.rsplit_once('-')?;
    let plain =
        |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    (plain(domain) && plain(region)).then(|| (domain.to_string(), region.to_string()))
}

/// The `Endpoint` of a domain with a server behind it, without a scheme as AWS reports it: the
/// `.localhost` host when MCLE is on loopback, else a path under the public base URL.
pub fn endpoint(public_base: &str, domain: &str, id: &str, region: &str) -> String {
    let base = public_base.trim_end_matches('/');
    let rest = base.split_once("://").map_or(base, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or(rest);
    let (name, port) = match authority.rsplit_once(':') {
        Some((n, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (n, format!(":{p}")),
        _ => (authority, String::new()),
    };
    if matches!(name, "localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0") {
        format!("search-{domain}-{id}.{region}.es.localhost{port}")
    } else {
        format!("{rest}{PREFIX}{region}/{domain}")
    }
}

/// The domain of that name: the caller's account's, else any account's, since an unsigned
/// request names none.
pub fn find(
    crud: &CrudEngine,
    sb: &SandboxId,
    account: &str,
    region: &str,
    domain: &str,
) -> Option<CrudRecord> {
    crud.get(sb, DOMAIN, &format!("{account}/{region}/{domain}"))
        .or_else(|| {
            let suffix = format!("/{region}/{domain}");
            crud.list(sb, DOMAIN, "")
                .into_iter()
                .find(|r| r.id.ends_with(&suffix))
        })
}

/// The part of a resource ARN after the domain for a request path. A path that may reach several
/// indices is written with `*`, so that a deny on any of them applies and only an allow that
/// covers them all does.
pub fn judged_path(path: &str) -> String {
    let mut segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if let Some(first) = segments.first_mut() {
        if *first == "_all" || first.contains([',', '*', '<']) {
            *first = "*";
        }
    }
    segments.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_paths() {
        let d = |h: &str| domain_host(h);
        assert_eq!(
            d("search-my-logs-abc123.us-east-1.es.localhost:4700"),
            Some(("my-logs".into(), "us-east-1".into()))
        );
        assert_eq!(
            d("vpc-d-x.eu-west-1.es.amazonaws.com"),
            Some(("d".into(), "eu-west-1".into()))
        );
        assert_eq!(d("es.us-east-1.amazonaws.com"), None);
        assert_eq!(
            endpoint("http://127.0.0.1:4700", "d", "x", "r"),
            "search-d-x.r.es.localhost:4700"
        );
        assert_eq!(
            endpoint("http://mcle:4700", "d", "x", "r"),
            "mcle:4700/_aws-es/r/d"
        );
        assert_eq!(judged_path("//secret/_search"), "secret/_search");
        assert_eq!(judged_path("a,secret/_search"), "*/_search");
        assert_eq!(judged_path("_all/_search"), "*/_search");
        assert_eq!(judged_path(""), "");
    }
}
