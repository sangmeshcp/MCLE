//! DNS record bodies: what a request may hold, and what the DNS server answers for it.

use mcle_cloud_ibm::records;
use mcle_sdk::CloudError;
use serde_json::{json, Value};
use std::net::{Ipv4Addr, Ipv6Addr};

const TYPES: [&str; 11] = [
    "A", "AAAA", "CAA", "CNAME", "LOC", "MX", "NS", "PTR", "SPF", "SRV", "TXT",
];
const MAX_CONTENT: usize = 4096;

fn invalid(msg: impl Into<String>) -> CloudError {
    records::invalid(msg)
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The full name of `name`, which may be relative to the zone or `@`.
fn absolute(name: &str, zone: &str) -> String {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    if name.is_empty() || name == "@" || name == zone {
        zone.to_string()
    } else if name.ends_with(&format!(".{zone}")) {
        name
    } else {
        format!("{name}.{zone}")
    }
}

/// The content IBM shows for a record built from `data`, checking the fields it needs.
fn from_data(rtype: &str, data: &Value) -> Result<String, CloudError> {
    let field = |k: &str| {
        text(&data[k]).ok_or_else(|| invalid(format!("data.{k} is required for {rtype} records")))
    };
    Ok(match rtype {
        "SRV" => format!(
            "{} {} {}",
            field("weight")?,
            field("port")?,
            field("target")?
        ),
        "CAA" => format!("0 {} \"{}\"", field("tag")?, field("value")?),
        _ => String::new(),
    })
}

/// The stored form of a create or update request. An update keeps what it does not send.
pub fn build(zone: &Value, body: &Value, current: Option<&Value>) -> Result<Value, CloudError> {
    let zone_name = zone["name"].as_str().unwrap_or_default();
    let sent = |k: &str| {
        body.get(k)
            .filter(|v| !v.is_null())
            .or_else(|| current.and_then(|c| c.get(k)))
    };
    let rtype = sent("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !TYPES.contains(&rtype.as_str()) {
        return Err(invalid(format!("type must be one of {}", TYPES.join(", "))));
    }
    let data = ["LOC", "SRV", "CAA"]
        .contains(&rtype.as_str())
        .then(|| sent("data").cloned())
        .map(|d| {
            d.filter(Value::is_object)
                .ok_or_else(|| invalid(format!("data is required for {rtype} records")))
        })
        .transpose()?;

    let mut name = body["name"].as_str().map(str::to_string);
    if let (Some(d), "SRV") = (&data, rtype.as_str()) {
        // An SRV record is named by its service and protocol, under `data.name`.
        if let (Some(service), Some(proto), Some(base)) =
            (text(&d["service"]), text(&d["proto"]), text(&d["name"]))
        {
            if !service.starts_with('_') || !proto.starts_with('_') {
                return Err(invalid("data.service and data.proto start with _"));
            }
            name = Some(format!("{service}.{proto}.{}", absolute(&base, zone_name)));
        }
    }
    let name = match name {
        Some(n) => absolute(&n, zone_name),
        None => current
            .and_then(|c| c["name"].as_str())
            .ok_or_else(|| invalid("name is required"))?
            .to_string(),
    };
    if name.len() > 253 || name.split('.').any(|l| l.is_empty() || l.len() > 63) {
        return Err(invalid("name is not a valid DNS name"));
    }

    let content = match &data {
        Some(d) => from_data(&rtype, d)?,
        None => sent("content")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty() && c.len() <= MAX_CONTENT)
            .ok_or_else(|| invalid("content is required"))?
            .to_string(),
    };
    if (rtype == "A" && content.parse::<Ipv4Addr>().is_err())
        || (rtype == "AAAA" && content.parse::<Ipv6Addr>().is_err())
    {
        return Err(invalid(format!("content is not a valid {rtype} address")));
    }

    let ttl = sent("ttl").and_then(Value::as_u64).unwrap_or(1);
    if ttl != 1 && !(60..=2_147_483_647).contains(&ttl) {
        return Err(invalid("ttl must be 1 (automatic) or at least 60"));
    }
    let proxiable = ["A", "AAAA", "CNAME"].contains(&rtype.as_str());
    let proxied = sent("proxied").and_then(Value::as_bool).unwrap_or(false);
    if proxied && !proxiable {
        return Err(invalid(format!("{rtype} records cannot be proxied")));
    }

    let mut out = json!({
        "type": rtype, "name": name, "content": content, "ttl": ttl,
        "proxiable": proxiable, "proxied": proxied,
        "zone_id": zone["id"], "zone_name": zone_name,
    });
    if rtype == "MX" {
        let priority = sent("priority")
            .and_then(Value::as_u64)
            .filter(|p| *p <= 65535)
            .ok_or_else(|| invalid("priority is required for MX records"))?;
        out["priority"] = json!(priority);
    }
    if let Some(d) = data {
        out["data"] = d;
    }
    Ok(out)
}

/// `(name, type, ttl, presentation value)` of a stored record; `None` if it is not served.
pub fn served(rec: &Value) -> Option<(String, String, u32, String)> {
    let rtype = rec["type"].as_str()?;
    let content = rec["content"].as_str()?;
    let host = |h: &str| format!("{}.", h.trim_end_matches('.'));
    let quoted = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let value = match rtype {
        "A" | "AAAA" => content.to_string(),
        "CNAME" | "NS" | "PTR" => host(content),
        "TXT" | "SPF" => quoted(content),
        "MX" => format!("{} {}", rec["priority"].as_u64()?, host(content)),
        "SRV" => {
            let d = &rec["data"];
            format!(
                "{} {} {} {}",
                text(&d["priority"])?,
                text(&d["weight"])?,
                text(&d["port"])?,
                host(&text(&d["target"])?)
            )
        }
        "CAA" => content.to_string(),
        _ => return None,
    };
    // An automatic TTL is served as five minutes.
    let ttl = match rec["ttl"].as_u64() {
        Some(1) | None => 300,
        Some(t) => u32::try_from(t).unwrap_or(300),
    };
    Some((
        rec["name"].as_str()?.to_string(),
        rtype.to_string(),
        ttl,
        value,
    ))
}
