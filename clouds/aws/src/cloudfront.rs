//! Which requests a CloudFront distribution answers: its domain name and its aliases. The AWS
//! adapter moves them under [`PREFIX`], where the CloudFront facade serves them.

use mcle_engine_crud::CrudEngine;
use mcle_sdk::io::RequestHead;
use mcle_sdk::{CrudRecord, Host, SandboxId};

pub const PREFIX: &str = "/_aws-cloudfront/";
/// Carries the query string as sent, which distributions forward and functions read encoded.
pub const RAW_QUERY: &str = "x-mcle-raw-query";
pub const DATA_SERVICE: &str = "cloudfront";

const RECORD: &str = "distribution";
const LOCAL: &str = ".cloudfront.localhost";

fn without_port(host: &str) -> String {
    host.rsplit_once(':')
        .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
        .map_or(host, |(n, _)| n)
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// A name MCLE or a cloud API answers, which no alias may take over.
fn reserved(name: &str, public_base: &str) -> bool {
    let own = public_base
        .split_once("://")
        .map_or(public_base, |(_, r)| r);
    name == "localhost"
        || name.starts_with('[')
        || name.parse::<std::net::IpAddr>().is_ok()
        || name.ends_with(".amazonaws.com")
        || name.ends_with(".localstack.cloud")
        || name == without_port(own.split('/').next().unwrap_or(own))
}

/// The CNAMEs of a stored distribution configuration.
pub fn aliases(config: &serde_json::Value) -> Vec<String> {
    let cname = &config["Aliases"]["Items"]["CNAME"];
    match cname.as_array() {
        Some(all) => all.iter().filter_map(|v| v.as_str()).collect(),
        None => cname.as_str().into_iter().collect::<Vec<_>>(),
    }
    .into_iter()
    .filter(|s| !s.is_empty())
    .map(str::to_ascii_lowercase)
    .collect()
}

/// The distribution that answers for `name` (lower case, without port).
pub fn find(host: &Host, sb: &SandboxId, name: &str) -> Option<CrudRecord> {
    let domain = match name.strip_suffix(LOCAL) {
        Some(id) => format!("{id}.cloudfront.net"),
        None => name.to_string(),
    };
    let mut all = CrudEngine::new(host).list(sb, RECORD, "");
    if let Some(i) = all
        .iter()
        .position(|r| r.body["DomainName"] == domain.as_str())
    {
        return Some(all.swap_remove(i));
    }
    let matches = |alias: &str| match alias.strip_prefix("*.") {
        Some(rest) => name
            .strip_suffix(rest)
            .is_some_and(|p| p.len() > 1 && p.ends_with('.')),
        None => alias == name,
    };
    // An exact alias beats a wildcard.
    let at = |exact: bool| {
        all.iter().position(|r| {
            aliases(&r.body["Config"])
                .iter()
                .any(|a| a.starts_with("*.") != exact && matches(a))
        })
    };
    let i = at(true).or_else(|| at(false))?;
    Some(all.swap_remove(i))
}

/// Moves a request for a distribution under [`PREFIX`].
pub(crate) fn rewrite(host: &Host, public_base: &str, head: &mut RequestHead) -> bool {
    head.headers.retain(|(k, _)| k != RAW_QUERY);
    let name = without_port(&head.host);
    let domain = name.ends_with(".cloudfront.net") || name.ends_with(LOCAL);
    if !domain {
        if reserved(&name, public_base) {
            return false;
        }
        let sandbox = SandboxId(
            head.header("x-mcle-sandbox")
                .map_or_else(|| SandboxId::default().0, str::to_string),
        );
        if find(host, &sandbox, &name).is_none() {
            return false;
        }
    }
    head.headers.push((RAW_QUERY.into(), head.query.clone()));
    head.path = format!("{PREFIX}{name}{}", head.path);
    true
}
