//! Context-based restrictions: network zones and rules, and their enforcement.
//!
//! A rule applies to a request when its enforcement mode is `enabled` and one of its resources
//! matches. A restriction errs towards applying: an attribute MCLE cannot judge for a request
//! counts as matching. An applicable rule allows the request only if
//! the caller's IP is in a zone one of its contexts names (`networkZoneId`) and not in that zone's
//! `excluded` list. Zone addresses of type `ipAddress`, `ipRange` and `subnet` are matched; `vpc`
//! and `serviceRef` addresses never match. A context with any attribute other than
//! `networkZoneId` (`endpointType`, `mfa`) cannot be judged, so it admits nothing.

use crate::access::{all, get};
use crate::target::Target;
use mcle_sdk::{Host, SandboxId};
use serde_json::Value;
use std::net::IpAddr;

pub const ZONE: &str = "cbr-zone";
pub const RULE: &str = "cbr-rule";

fn bits(ip: IpAddr) -> u128 {
    match ip {
        IpAddr::V4(v) => u128::from(v.to_bits()),
        IpAddr::V6(v) => v.to_bits(),
    }
}

/// Whether `value` (an `ipAddress`, `ipRange` or `subnet` address) is a well-formed address.
pub fn valid_address(kind: &str, value: &str) -> bool {
    match kind {
        "ipAddress" => value.parse::<IpAddr>().is_ok(),
        "ipRange" => value.split_once('-').is_some_and(|(a, b)| {
            matches!((a.parse::<IpAddr>(), b.parse::<IpAddr>()), (Ok(a), Ok(b)) if a.is_ipv4() == b.is_ipv4() && bits(a) <= bits(b))
        }),
        "subnet" => value.split_once('/').is_some_and(|(a, n)| {
            match (a.parse::<IpAddr>(), n.parse::<u32>()) {
                (Ok(a), Ok(n)) => n <= if a.is_ipv4() { 32 } else { 128 },
                _ => false,
            }
        }),
        "vpc" | "serviceRef" => true,
        _ => false,
    }
}

fn contains(address: &Value, ip: IpAddr) -> bool {
    let value = address["value"].as_str().unwrap_or_default();
    let same_family = |a: IpAddr| a.is_ipv4() == ip.is_ipv4();
    match address["type"].as_str().unwrap_or_default() {
        "ipAddress" => value.parse::<IpAddr>().is_ok_and(|a| a == ip),
        "ipRange" => value.split_once('-').is_some_and(|(a, b)| {
            match (a.parse::<IpAddr>(), b.parse::<IpAddr>()) {
                (Ok(a), Ok(b)) if same_family(a) => bits(a) <= bits(ip) && bits(ip) <= bits(b),
                _ => false,
            }
        }),
        "subnet" => value.split_once('/').is_some_and(|(a, n)| {
            let (Ok(a), Ok(n)) = (a.parse::<IpAddr>(), n.parse::<u32>()) else {
                return false;
            };
            let width = if a.is_ipv4() { 32 } else { 128 };
            if !same_family(a) || n > width {
                return false;
            }
            let shift = width - n;
            let mask = if shift >= 128 { 0 } else { u128::MAX << shift };
            bits(a) & mask == bits(ip) & mask
        }),
        _ => false,
    }
}

/// Whether `ip` is in `zone`.
pub fn in_zone(zone: &Value, ip: IpAddr) -> bool {
    let list = |k: &str| zone[k].as_array().cloned().unwrap_or_default();
    list("addresses").iter().any(|a| contains(a, ip))
        && !list("excluded").iter().any(|a| contains(a, ip))
}

fn attr<'a>(attrs: &'a Value, name: &str) -> Option<&'a str> {
    attrs
        .as_array()?
        .iter()
        .find(|a| a["name"] == name)
        .and_then(|a| a["value"].as_str())
}

fn applies(rule: &Value, account: &str, target: &Target) -> bool {
    rule["resources"].as_array().into_iter().flatten().any(|r| {
        r["attributes"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|a| target.holds(account, a).unwrap_or(true))
    })
}

/// The ID of an enabled rule that blocks a request from `ip`, if any.
pub fn denied(
    host: &Host,
    sb: &SandboxId,
    account: &str,
    target: &Target,
    ip: &str,
) -> Option<String> {
    let ip: IpAddr = ip.parse().ok()?;
    all(host, sb, RULE).into_iter().find_map(|rule| {
        if rule["enforcement_mode"].as_str().unwrap_or("enabled") != "enabled"
            || !applies(&rule, account, target)
        {
            return None;
        }
        let allowed = rule["contexts"].as_array().into_iter().flatten().any(|c| {
            let judged = c["attributes"]
                .as_array()
                .is_some_and(|a| a.iter().all(|a| a["name"] == "networkZoneId"));
            attr(&c["attributes"], "networkZoneId")
                .filter(|_| judged)
                .is_some_and(|ids| {
                    ids.split(',')
                        .filter_map(|id| get(host, sb, ZONE, id.trim()))
                        .any(|z| in_zone(&z, ip))
                })
        });
        (!allowed).then(|| rule["id"].as_str().unwrap_or_default().to_string())
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn zone_membership() {
        let zone = json!({
            "addresses": [
                {"type": "ipAddress", "value": "169.23.56.234"},
                {"type": "ipRange", "value": "169.23.22.0-169.23.22.255"},
                {"type": "subnet", "value": "10.0.0.0/8"},
                {"type": "subnet", "value": "2001:db8::/32"},
                {"type": "vpc", "value": "crn:v1:bluemix:public:is:us-south:a/x::vpc:y"},
            ],
            "excluded": [{"type": "ipAddress", "value": "10.1.1.1"}],
        });
        for (ip, want) in [
            ("169.23.56.234", true),
            ("169.23.22.17", true),
            ("169.23.23.1", false),
            ("10.200.0.4", true),
            ("10.1.1.1", false),
            ("2001:db8::1", true),
            ("2001:db9::1", false),
            ("127.0.0.1", false),
        ] {
            assert_eq!(in_zone(&zone, ip.parse().unwrap()), want, "{ip}");
        }
        assert!(valid_address("ipRange", "1.1.1.1-1.1.1.9"));
        assert!(!valid_address("ipRange", "1.1.1.9-1.1.1.1"));
        assert!(!valid_address("subnet", "10.0.0.0/33"));
        assert!(!valid_address("ipAddress", "300.1.1.1"));
    }
}
