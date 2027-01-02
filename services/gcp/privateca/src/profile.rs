//! What goes into a certificate: the request's values, a template's and the pool's policy.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use mcle_cloud_gcp::aip::{invalid, precondition};
use mcle_engine_pki::x509::{AltName, Attribute, KeyType, PublicKey, Request};
use mcle_sdk::CloudError;
use rcgen::{
    BasicConstraints, CertificateParams, CustomExtension, ExtendedKeyUsagePurpose, IsCa,
    KeyUsagePurpose,
};
use serde_json::{json, Map, Value};
use std::net::IpAddr;

/// Subject members in the order they are written: the attribute's DER identifier and whether
/// its value is a `PrintableString`.
const SUBJECT: [(&str, &[u8], bool); 8] = [
    ("countryCode", &[0x55, 4, 6], true),
    ("province", &[0x55, 4, 8], false),
    ("locality", &[0x55, 4, 7], false),
    ("streetAddress", &[0x55, 4, 9], false),
    ("postalCode", &[0x55, 4, 17], false),
    ("organization", &[0x55, 4, 10], false),
    ("organizationalUnit", &[0x55, 4, 11], false),
    ("commonName", &[0x55, 4, 3], false),
];

const BASE_USAGES: [(&str, KeyUsagePurpose); 9] = [
    ("digitalSignature", KeyUsagePurpose::DigitalSignature),
    ("contentCommitment", KeyUsagePurpose::ContentCommitment),
    ("keyEncipherment", KeyUsagePurpose::KeyEncipherment),
    ("dataEncipherment", KeyUsagePurpose::DataEncipherment),
    ("keyAgreement", KeyUsagePurpose::KeyAgreement),
    ("certSign", KeyUsagePurpose::KeyCertSign),
    ("crlSign", KeyUsagePurpose::CrlSign),
    ("encipherOnly", KeyUsagePurpose::EncipherOnly),
    ("decipherOnly", KeyUsagePurpose::DecipherOnly),
];

const EXTENDED_USAGES: [&str; 6] = [
    "serverAuth",
    "clientAuth",
    "codeSigning",
    "emailProtection",
    "timeStamping",
    "ocspSigning",
];

/// Drops the members proto3 JSON leaves out: nulls and empty lists. Clients send them and
/// expect not to get them back.
pub(crate) fn prune(v: &mut Value) {
    match v {
        Value::Object(o) => {
            o.retain(|_, v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()));
            o.values_mut().for_each(prune);
        }
        Value::Array(a) => a.iter_mut().for_each(prune),
        _ => {}
    }
}

/// `3600s` as seconds.
pub(crate) fn seconds(duration: &Value, field: &str) -> Result<Option<i64>, CloudError> {
    if duration.is_null() {
        return Ok(None);
    }
    duration
        .as_str()
        .and_then(|d| d.strip_suffix('s'))
        .and_then(|d| d.split('.').next())
        .and_then(|d| d.parse::<i64>().ok())
        .filter(|d| (0..=1_000_000_000).contains(d))
        .map(Some)
        .ok_or_else(|| invalid(format!("Invalid duration in `{field}`.")))
}

fn strings<'a>(list: &'a Value, field: &str) -> Result<Vec<&'a str>, CloudError> {
    match list {
        Value::Null => Ok(Vec::new()),
        Value::Array(a) => a
            .iter()
            .map(|v| v.as_str().filter(|s| !s.is_empty()))
            .collect::<Option<_>>()
            .ok_or_else(|| invalid(format!("`{field}` must list strings."))),
        _ => Err(invalid(format!("`{field}` must be a list."))),
    }
}

/// An `ObjectId`'s arcs.
fn object_id(v: &Value) -> Result<Vec<u64>, CloudError> {
    let arcs: Option<Vec<u64>> = v["objectIdPath"].as_array().and_then(|a| {
        a.iter()
            .map(|n| n.as_u64().or_else(|| n.as_str()?.parse().ok()))
            .collect()
    });
    arcs.filter(|a| a.len() >= 2 && a[0] <= 2)
        .ok_or_else(|| invalid("objectIdPath must name an object identifier."))
}

fn empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.values().all(empty),
        _ => false,
    }
}

/// Refuses members of `X509Parameters` that MCLE cannot write.
pub(crate) fn check_x509(x: &Value) -> Result<(), CloudError> {
    let Some(members) = x.as_object() else {
        return match x.is_null() {
            true => Ok(()),
            false => Err(invalid("X.509 parameters must be an object.")),
        };
    };
    for (name, value) in members {
        match name.as_str() {
            "keyUsage" | "caOptions" | "additionalExtensions" => {}
            _ if empty(value) => {}
            other => return Err(invalid(format!("MCLE does not write `{other}`."))),
        }
    }
    for usage in x["keyUsage"]["unknownExtendedKeyUsages"]
        .as_array()
        .into_iter()
        .flatten()
    {
        object_id(usage)?;
    }
    for extension in x["additionalExtensions"].as_array().into_iter().flatten() {
        let arcs = object_id(&extension["objectId"])?;
        if arcs.starts_with(&[2, 5, 29]) {
            return Err(invalid(
                "Standard extensions are set with their own fields, not additionalExtensions.",
            ));
        }
        if STANDARD
            .decode(extension["value"].as_str().unwrap_or_default())
            .is_err()
        {
            return Err(invalid("An extension value must be base64."));
        }
    }
    Ok(())
}

/// Adds the values a template or pool sets to those requested. A value both set differently
/// is an error.
pub(crate) fn merge(requested: &mut Value, fixed: &Value) -> Result<(), CloudError> {
    let conflict = || invalid("The request conflicts with the values the policy sets.");
    match (requested, fixed) {
        (_, Value::Null) => {}
        (r, f) if r.is_null() => *r = f.clone(),
        (Value::Object(r), Value::Object(f)) => {
            for (k, v) in f {
                let slot = r.entry(k.clone()).or_insert(Value::Null);
                // Usages add up; everything else must agree.
                match (k.as_str(), slot.as_bool(), v.as_bool()) {
                    (k, Some(a), Some(b)) if k != "isCa" => *slot = json!(a || b),
                    _ => merge(slot, v)?,
                }
            }
        }
        (Value::Array(r), Value::Array(f)) => {
            for v in f {
                if !r.contains(v) {
                    r.push(v.clone());
                }
            }
        }
        (r, f) => {
            if r != f {
                return Err(conflict());
            }
        }
    }
    Ok(())
}

/// Drops the requested values that a `passthroughExtensions` constraint does not allow.
pub(crate) fn passthrough(requested: &mut Value, constraints: &Value) {
    if constraints.is_null() {
        return;
    }
    let known: Vec<&str> = constraints["knownExtensions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let additional = constraints["additionalExtensions"].clone();
    let Some(o) = requested.as_object_mut() else {
        return;
    };
    if !known.contains(&"CA_OPTIONS") {
        o.remove("caOptions");
    }
    if let Some(usage) = o.get_mut("keyUsage").and_then(Value::as_object_mut) {
        if !known.contains(&"BASE_KEY_USAGE") {
            usage.remove("baseKeyUsage");
        }
        if !known.contains(&"EXTENDED_KEY_USAGE") {
            usage.remove("extendedKeyUsage");
            usage.remove("unknownExtendedKeyUsages");
        }
    }
    if let Some(extensions) = o
        .get_mut("additionalExtensions")
        .and_then(Value::as_array_mut)
    {
        extensions.retain(|e| {
            additional
                .as_array()
                .is_some_and(|a| a.iter().any(|id| *id == e["objectId"]))
        });
    }
}

/// Writes checked `X509Parameters` into `p`.
pub(crate) fn apply(x: &Value, p: &mut CertificateParams) -> Result<(), CloudError> {
    let usage = &x["keyUsage"];
    for (name, purpose) in BASE_USAGES {
        if usage["baseKeyUsage"][name] == true {
            p.key_usages.push(purpose);
        }
    }
    for name in EXTENDED_USAGES {
        if usage["extendedKeyUsage"][name] != true {
            continue;
        }
        use ExtendedKeyUsagePurpose as Eku;
        p.extended_key_usages.push(match name {
            "serverAuth" => Eku::ServerAuth,
            "clientAuth" => Eku::ClientAuth,
            "codeSigning" => Eku::CodeSigning,
            "timeStamping" => Eku::TimeStamping,
            "ocspSigning" => Eku::OcspSigning,
            _ => Eku::Other(vec![1, 3, 6, 1, 5, 5, 7, 3, 4]),
        });
    }
    for other in usage["unknownExtendedKeyUsages"]
        .as_array()
        .into_iter()
        .flatten()
    {
        p.extended_key_usages
            .push(ExtendedKeyUsagePurpose::Other(object_id(other)?));
    }
    let ca = &x["caOptions"];
    p.is_ca = match (ca["isCa"].as_bool(), ca["maxIssuerPathLength"].as_i64()) {
        (Some(true), Some(n)) => IsCa::Ca(BasicConstraints::Constrained(
            u8::try_from(n).map_err(|_| invalid("Invalid maxIssuerPathLength."))?,
        )),
        (Some(true), None) => IsCa::Ca(BasicConstraints::Unconstrained),
        (_, Some(_)) => return Err(invalid("maxIssuerPathLength requires isCa.")),
        (Some(false), None) => IsCa::ExplicitNoCa,
        (None, None) => IsCa::NoCa,
    };
    for extension in x["additionalExtensions"].as_array().into_iter().flatten() {
        let content = STANDARD
            .decode(extension["value"].as_str().unwrap_or_default())
            .map_err(|_| invalid("An extension value must be base64."))?;
        let mut e = CustomExtension::from_oid_content(&object_id(&extension["objectId"])?, content);
        e.set_criticality(extension["critical"] == true);
        p.custom_extensions.push(e);
    }
    Ok(())
}

/// The `X509Parameters` a signing request asks for.
pub(crate) fn requested(request: &Request) -> Result<Value, CloudError> {
    if !request.other_extensions.is_empty() {
        return Err(invalid(
            "MCLE takes subject alternative names, key usages and basic constraints from a \
             signing request; ask for other extensions with a config or a certificate template.",
        ));
    }
    let mut x = Map::new();
    if let Some((is_ca, path)) = request.basic_constraints {
        let mut options = json!({ "isCa": is_ca });
        if let Some(path) = path.filter(|_| is_ca) {
            options["maxIssuerPathLength"] = json!(path);
        }
        x.insert("caOptions".into(), options);
    }
    let mut base = Map::new();
    for bit in &request.key_usage {
        if let Some((name, _)) = BASE_USAGES.get(*bit) {
            base.insert((*name).into(), json!(true));
        }
    }
    let mut extended = Map::new();
    let mut unknown = Vec::new();
    for oid in &request.extended_key_usage {
        // id-kp is 1.3.6.1.5.5.7.3.
        let name = match oid.strip_prefix(&[0x2b, 6, 1, 5, 5, 7, 3][..]) {
            Some([1]) => Some("serverAuth"),
            Some([2]) => Some("clientAuth"),
            Some([3]) => Some("codeSigning"),
            Some([4]) => Some("emailProtection"),
            Some([8]) => Some("timeStamping"),
            Some([9]) => Some("ocspSigning"),
            _ => None,
        };
        match name {
            Some(name) => drop(extended.insert(name.into(), json!(true))),
            None => unknown.push(json!({ "objectIdPath": mcle_engine_pki::arcs(oid) })),
        }
    }
    if !(base.is_empty() && extended.is_empty() && unknown.is_empty()) {
        x.insert(
            "keyUsage".into(),
            json!({"baseKeyUsage": base, "extendedKeyUsage": extended,
                   "unknownExtendedKeyUsages": unknown}),
        );
    }
    Ok(Value::Object(x))
}

pub(crate) fn subject(subject: &Value) -> Result<Vec<Attribute>, CloudError> {
    let Some(members) = subject.as_object() else {
        return match subject.is_null() {
            true => Ok(Vec::new()),
            false => Err(invalid("`subject` must be an object.")),
        };
    };
    if let Some((name, _)) = members
        .iter()
        .find(|(k, v)| !empty(v) && !SUBJECT.iter().any(|(m, _, _)| m == k))
    {
        return Err(invalid(format!(
            "MCLE does not write the subject member `{name}`."
        )));
    }
    let mut out = Vec::new();
    for (member, oid, printable) in SUBJECT {
        if let Some(value) = subject[member].as_str().filter(|v| !v.is_empty()) {
            if value.len() > 128 || (member == "countryCode" && value.len() != 2) {
                return Err(invalid(format!("Invalid {member}.")));
            }
            out.push(Attribute {
                oid: oid.to_vec(),
                tag: if printable { 0x13 } else { 0x0c },
                value: value.to_string(),
            });
        }
    }
    Ok(out)
}

/// The `Subject` that names `attributes`, as far as it has members for them.
pub(crate) fn describe_subject(attributes: &[Attribute]) -> Value {
    let mut out = Map::new();
    for a in attributes {
        if let Some((member, _, _)) = SUBJECT.iter().find(|(_, oid, _)| *oid == a.oid) {
            out.insert((*member).to_string(), json!(a.value));
        }
    }
    Value::Object(out)
}

pub(crate) fn alternative_names(san: &Value) -> Result<Vec<AltName>, CloudError> {
    if !empty(&san["customSans"]) {
        return Err(invalid(
            "MCLE does not write custom subject alternative names.",
        ));
    }
    let mut out = Vec::new();
    for n in strings(&san["dnsNames"], "dnsNames")? {
        out.push(AltName::Dns(n.into()));
    }
    for n in strings(&san["emailAddresses"], "emailAddresses")? {
        out.push(AltName::Email(n.into()));
    }
    for n in strings(&san["ipAddresses"], "ipAddresses")? {
        let ip: IpAddr = n
            .parse()
            .map_err(|_| invalid(format!("Invalid IP address {n}.")))?;
        out.push(AltName::Ip(match ip {
            IpAddr::V4(v) => v.octets().to_vec(),
            IpAddr::V6(v) => v.octets().to_vec(),
        }));
    }
    for n in strings(&san["uris"], "uris")? {
        out.push(AltName::Uri(n.into()));
    }
    Ok(out)
}

pub(crate) fn describe_names(names: &[AltName]) -> Value {
    let mut out = Map::new();
    for name in names {
        let (member, value) = match name {
            AltName::Dns(n) => ("dnsNames", n.clone()),
            AltName::Email(n) => ("emailAddresses", n.clone()),
            AltName::Uri(n) => ("uris", n.clone()),
            AltName::Ip(b) => (
                "ipAddresses",
                match b.len() {
                    4 => <[u8; 4]>::try_from(b.as_slice()).map(IpAddr::from).ok(),
                    _ => <[u8; 16]>::try_from(b.as_slice()).map(IpAddr::from).ok(),
                }
                .map(|ip| ip.to_string())
                .unwrap_or_default(),
            ),
        };
        if let Some(list) = out
            .entry(member)
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            list.push(json!(value));
        }
    }
    Value::Object(out)
}

/// A pool's `allowedKeyTypes`, when it lists any.
pub(crate) fn check_key_type(allowed: &Value, key: &PublicKey) -> Result<(), CloudError> {
    let Some(allowed) = allowed.as_array().filter(|a| !a.is_empty()) else {
        return Ok(());
    };
    let size = key.size_bits() as i64;
    let limit = |v: &Value| {
        v.as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .or(v.as_i64())
    };
    let ok = allowed.iter().any(|t| match key.kind {
        KeyType::Rsa => t.get("rsa").is_some_and(|r| {
            // With no bounds the smallest accepted modulus is 2048 bits.
            size >= limit(&r["minModulusSize"])
                .filter(|n| *n > 0)
                .unwrap_or(2048)
                && limit(&r["maxModulusSize"])
                    .filter(|n| *n > 0)
                    .is_none_or(|n| size <= n)
        }),
        KeyType::P256 => t["ellipticCurve"]["signatureAlgorithm"] == "ECDSA_P256",
        KeyType::P384 => t["ellipticCurve"]["signatureAlgorithm"] == "ECDSA_P384",
    });
    match ok {
        true => Ok(()),
        false => Err(precondition(
            "The CA pool's issuance policy does not allow this key type.",
        )),
    }
}
