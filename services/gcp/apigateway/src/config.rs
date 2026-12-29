//! The part of an OpenAPI 2.0 document a gateway acts on. Everything MCLE would have to ignore
//! is refused when the config is created.

use mcle_cloud_gcp::flows::yaml;
use mcle_sdk::CloudError;
use serde_json::{Map, Value};

const METHODS: [&str; 7] = ["get", "put", "post", "delete", "options", "head", "patch"];

#[derive(Clone)]
pub struct Backend {
    pub address: String,
    pub append_path: bool,
    pub jwt_audience: Option<String>,
    pub disable_auth: bool,
    pub deadline: std::time::Duration,
}

#[derive(Clone)]
pub enum Scheme {
    ApiKey {
        name: String,
        header: bool,
    },
    Jwt {
        issuer: String,
        jwks_uri: String,
        audiences: Vec<String>,
    },
}

pub struct Operation {
    pub method: String,
    /// Path template segments, including `basePath`.
    pub segments: Vec<String>,
    pub backend: Backend,
    /// Alternatives, each of which needs all its schemes.
    pub security: Vec<Vec<Scheme>>,
}

fn invalid(message: impl std::fmt::Display) -> CloudError {
    CloudError::invalid(format!("Cannot convert to service config. {message}"))
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().filter(|s| !s.is_empty())
}

fn refuse(o: &Value, at: &str) -> Result<(), CloudError> {
    match [
        "x-google-management",
        "x-google-quota",
        "x-google-endpoints",
        "x-google-allow",
    ]
    .iter()
    .find(|k| o.get(**k).is_some())
    {
        Some(k) => Err(invalid(format!("{at}: MCLE does not support `{k}`"))),
        None => Ok(()),
    }
}

fn backend(v: &Value, operation_level: bool) -> Result<Backend, CloudError> {
    let address =
        text(v, "address").ok_or_else(|| invalid("x-google-backend requires an address"))?;
    if !(address.starts_with("http://") || address.starts_with("https://")) {
        return Err(invalid(format!(
            "x-google-backend address {address:?} must be an http or https URL"
        )));
    }
    let translation = match text(v, "path_translation") {
        None => !operation_level,
        Some("APPEND_PATH_TO_ADDRESS") => true,
        Some("CONSTANT_ADDRESS") => false,
        Some(other) => return Err(invalid(format!("unknown path_translation {other:?}"))),
    };
    if let Some(p) = text(v, "protocol").filter(|p| !matches!(*p, "http/1.1" | "h2")) {
        return Err(invalid(format!("unknown backend protocol {p:?}")));
    }
    Ok(Backend {
        address: address.to_string(),
        append_path: translation,
        jwt_audience: text(v, "jwt_audience").map(str::to_string),
        disable_auth: v["disable_auth"] == true,
        deadline: std::time::Duration::from_secs_f64(
            v["deadline"].as_f64().filter(|d| *d > 0.0).unwrap_or(15.0),
        ),
    })
}

fn scheme(name: &str, v: &Value) -> Result<Scheme, CloudError> {
    match v["type"].as_str() {
        Some("apiKey") => {
            let header = match v["in"].as_str() {
                Some("header") => true,
                Some("query") => false,
                _ => return Err(invalid(format!("{name}: `in` must be query or header"))),
            };
            let name = text(v, "name").ok_or_else(|| invalid("apiKey requires a name"))?;
            Ok(Scheme::ApiKey {
                name: name.to_string(),
                header,
            })
        }
        Some("oauth2") => {
            let issuer = text(v, "x-google-issuer")
                .ok_or_else(|| invalid(format!("{name}: x-google-issuer is required")))?;
            let jwks_uri = text(v, "x-google-jwks_uri")
                .ok_or_else(|| invalid(format!("{name}: x-google-jwks_uri is required")))?;
            if v.get("x-google-jwt-locations").is_some() {
                return Err(invalid(format!(
                    "{name}: MCLE does not support x-google-jwt-locations"
                )));
            }
            Ok(Scheme::Jwt {
                issuer: issuer.to_string(),
                jwks_uri: jwks_uri.to_string(),
                audiences: text(v, "x-google-audiences")
                    .map(|a| a.split(',').map(|a| a.trim().to_string()).collect())
                    .unwrap_or_default(),
            })
        }
        _ => Err(invalid(format!(
            "{name}: only apiKey and oauth2 (JWT) security definitions are supported"
        ))),
    }
}

fn requirements(
    security: &Value,
    definitions: &Map<String, Value>,
) -> Result<Vec<Vec<Scheme>>, CloudError> {
    security
        .as_array()
        .into_iter()
        .flatten()
        .map(|alternative| {
            alternative
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, _)| {
                    let def = definitions.get(name).ok_or_else(|| {
                        invalid(format!("security definition {name:?} is not declared"))
                    })?;
                    scheme(name, def)
                })
                .collect()
        })
        .collect()
}

fn segments(path: &str) -> impl Iterator<Item = String> + '_ {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn parse(source: &str) -> Result<Vec<Operation>, CloudError> {
    let doc = serde_json::from_str::<Value>(source)
        .or_else(|_| yaml::parse(source))
        .map_err(|e| invalid(format!("The document is neither JSON nor YAML: {e}")))?;
    let version = &doc["swagger"];
    if version.as_str() != Some("2.0") && version.as_f64() != Some(2.0) {
        return Err(invalid(
            "Only OpenAPI 2.0 (`swagger: \"2.0\"`) is supported",
        ));
    }
    refuse(&doc, "document")?;
    let empty = Map::new();
    let definitions = doc["securityDefinitions"].as_object().unwrap_or(&empty);
    let default = doc.get("x-google-backend");
    let base: Vec<String> = segments(doc["basePath"].as_str().unwrap_or_default()).collect();
    let paths = doc["paths"]
        .as_object()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| invalid("`paths` is required"))?;
    let mut out = Vec::new();
    for (path, item) in paths {
        for (method, op) in item.as_object().into_iter().flatten() {
            if !METHODS.contains(&method.as_str()) {
                continue;
            }
            let at = format!("{method} {path}");
            refuse(op, &at)?;
            let chosen = match (op.get("x-google-backend"), default) {
                (Some(b), _) => backend(b, true)?,
                (None, Some(b)) => backend(b, false)?,
                (None, None) => return Err(invalid(format!("{at}: x-google-backend is required"))),
            };
            let security = op.get("security").unwrap_or(&doc["security"]);
            let mut segs = base.clone();
            segs.extend(segments(path));
            out.push(Operation {
                method: method.to_ascii_uppercase(),
                segments: segs,
                backend: chosen,
                security: requirements(security, definitions)?,
            });
        }
    }
    Ok(out)
}

/// The documents of a config, decoded.
pub fn documents(body: &Value) -> Result<Vec<String>, CloudError> {
    body["openapiDocuments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            d["document"]["contents"]
                .as_str()
                .and_then(crate::decode)
                .and_then(|b| String::from_utf8(b).ok())
                .ok_or_else(|| invalid("document.contents must be base64 encoded text"))
        })
        .collect()
}

pub fn operations(body: &Value) -> Result<Vec<Operation>, CloudError> {
    let mut all = Vec::new();
    for d in documents(body)? {
        all.extend(parse(&d)?);
    }
    Ok(all)
}

pub fn check(body: &Value) -> Result<(), CloudError> {
    if body["grpcServices"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
        || body["managedServiceConfigs"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    {
        return Err(invalid("MCLE supports only openapiDocuments"));
    }
    if operations(body)?.is_empty() {
        return Err(invalid(
            "openapiDocuments with at least one operation are required",
        ));
    }
    Ok(())
}
