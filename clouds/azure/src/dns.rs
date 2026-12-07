//! Azure DNS and Private DNS record sets in presentation format, for the DNS server.

use mcle_engine_crud::CrudEngine;
use mcle_engine_dns::{DnsEngine, RecordSet};
use mcle_sdk::{CloudError, SandboxId};
use serde_json::Value;

fn field<'a>(v: &'a Value, name: &str) -> &'a Value {
    v.as_object()
        .and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)))
        .map_or(&Value::Null, |(_, v)| v)
}

fn list<'a>(v: &'a Value, name: &str) -> impl Iterator<Item = &'a Value> {
    field(v, name).as_array().into_iter().flatten()
}

fn s(v: &Value, k: &str) -> String {
    match field(v, k) {
        Value::String(x) => x.clone(),
        Value::Null => String::new(),
        x => x.to_string(),
    }
}

fn quote(t: &str) -> String {
    format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The record data of one record set's `properties`.
pub fn values(rtype: &str, p: &Value) -> Vec<String> {
    let host = |h: String| if h.ends_with('.') { h } else { format!("{h}.") };
    match rtype {
        "A" => list(p, "ARecords").map(|r| s(r, "ipv4Address")).collect(),
        "AAAA" => list(p, "AAAARecords")
            .map(|r| s(r, "ipv6Address"))
            .collect(),
        "CNAME" => {
            let c = s(field(p, "CNAMERecord"), "cname");
            if c.is_empty() {
                vec![]
            } else {
                vec![host(c)]
            }
        }
        "NS" => list(p, "NSRecords")
            .map(|r| host(s(r, "nsdname")))
            .collect(),
        "PTR" => list(p, "PTRRecords")
            .map(|r| host(s(r, "ptrdname")))
            .collect(),
        "MX" => list(p, "MXRecords")
            .map(|r| format!("{} {}", s(r, "preference"), host(s(r, "exchange"))))
            .collect(),
        "SRV" => list(p, "SRVRecords")
            .map(|r| {
                format!(
                    "{} {} {} {}",
                    s(r, "priority"),
                    s(r, "weight"),
                    s(r, "port"),
                    host(s(r, "target"))
                )
            })
            .collect(),
        "TXT" => list(p, "TXTRecords")
            .map(|r| {
                list(r, "value")
                    .filter_map(Value::as_str)
                    .map(quote)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect(),
        "CAA" => list(p, "caaRecords")
            .map(|r| {
                format!(
                    "{} {} {}",
                    s(r, "flags"),
                    s(r, "tag"),
                    quote(&s(r, "value"))
                )
            })
            .collect(),
        "SOA" => {
            let r = field(p, "SOARecord");
            if r.is_null() {
                return vec![];
            }
            let email = host(s(r, "email").replacen('@', ".", 1));
            vec![format!(
                "{} {email} {} {} {} {} {}",
                host(s(r, "host")),
                s(r, "serialNumber"),
                s(r, "refreshTime"),
                s(r, "retryTime"),
                s(r, "expireTime"),
                s(r, "minimumTTL")
            )]
        }
        _ => vec![],
    }
}

/// Publishes every zone of crud type `zone_type` (its record sets are of type `record_set`)
/// under keys starting with `key_prefix`, and drops published zones that no longer exist.
pub fn publish(
    crud: &CrudEngine,
    dns: &DnsEngine,
    sb: &SandboxId,
    zone_type: &str,
    key_prefix: &str,
    private: bool,
) -> Result<(), CloudError> {
    let zones = crud.list(sb, zone_type, "");
    let sets = crud.list(sb, "record_set", "");
    let keys: Vec<String> = zones
        .iter()
        .map(|z| format!("{key_prefix}{}", z.id.to_ascii_lowercase()))
        .collect();
    for (k, _) in dns.zones(sb) {
        if k.starts_with(key_prefix) && !keys.contains(&k) {
            dns.delete_zone(sb, &k);
        }
    }
    for (z, key) in zones.iter().zip(keys) {
        let zid = format!("{}/", z.id.to_ascii_lowercase());
        let records = sets
            .iter()
            .filter_map(|r| {
                let rest = r.id.to_ascii_lowercase().strip_prefix(&zid)?.to_string();
                let (rtype, name) = rest.split_once('/')?;
                let rtype = rtype.to_ascii_uppercase();
                let p = &r.body["properties"];
                let name = if name == "@" {
                    z.name.clone()
                } else {
                    format!("{}.{}", r.name, z.name)
                };
                let ttl = field(p, "TTL")
                    .as_u64()
                    .and_then(|t| u32::try_from(t).ok())
                    .unwrap_or(3600);
                Some(RecordSet::new(&name, &rtype, ttl, values(&rtype, p)))
            })
            .collect();
        dns.put_zone(sb, &key, &z.name, private, records)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn record_data() {
        let p = json!({"MXRecords": [{"preference": 10, "exchange": "mail.ex.com"}],
                       "txtRecords": [{"value": ["a", "b\"c"]}]});
        assert_eq!(values("MX", &p), vec!["10 mail.ex.com."]);
        assert_eq!(values("TXT", &p), vec![r#""a" "b\"c""#]);
        let soa = json!({"SOARecord": {"host": "ns1.", "email": "admin.ex.com", "serialNumber": 1,
            "refreshTime": 3600, "retryTime": 300, "expireTime": 2419200, "minimumTTL": 300}});
        assert_eq!(
            values("SOA", &soa),
            vec!["ns1. admin.ex.com. 1 3600 300 2419200 300"]
        );
    }
}
