//! What may be written about each service: the generated member models.

use mcle_sdk::route::{Route, RouteMatch, RouteRequest, RouteTable};
use mcle_sdk::OpId;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Model {
    pub cloud: String,
    pub service: String,
    pub protocol: String,
    pub signing: String,
    pub target_prefix: Option<String>,
    pub version: String,
    pub hosts: Vec<String>,
    pub ops: BTreeMap<String, Op>,
    pub shapes: BTreeMap<String, Shape>,
    #[serde(skip)]
    table: OnceLock<(RouteTable, Vec<String>)>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Op {
    pub routes: Vec<RouteDef>,
    #[serde(rename = "in")]
    pub input: Option<String>,
    #[serde(rename = "out")]
    pub output: Option<String>,
    /// Query parameters every request of this operation carries.
    pub literal: Vec<(String, String)>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RouteDef {
    pub method: Option<String>,
    pub path: Option<String>,
    pub query: Vec<String>,
    pub target: Option<String>,
    pub action: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Shape {
    #[serde(rename = "type")]
    pub kind: String,
    pub members: BTreeMap<String, Member>,
    pub member: Option<String>,
    pub item: Option<String>,
    pub key: Option<String>,
    pub value: Option<String>,
    #[serde(rename = "keyName")]
    pub key_name: Option<String>,
    #[serde(rename = "valueName")]
    pub value_name: Option<String>,
    #[serde(rename = "enum")]
    pub values: Vec<serde_json::Value>,
    pub secret: bool,
    pub xml: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Member {
    pub shape: String,
    /// Name in JSON, or of the header or query parameter.
    pub wire: Option<String>,
    pub xml: Option<String>,
    #[serde(rename = "in")]
    pub location: Option<String>,
    pub flat: bool,
    pub attr: bool,
    pub secret: bool,
    pub payload: bool,
}

fn primitive(name: &str) -> &'static Shape {
    static ALL: OnceLock<BTreeMap<&'static str, Shape>> = OnceLock::new();
    static UNIT: OnceLock<Shape> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        ["string", "number", "bool", "blob", "timestamp", "document"]
            .into_iter()
            .map(|k| {
                let shape = Shape {
                    kind: k.to_string(),
                    ..Shape::default()
                };
                (k, shape)
            })
            .collect()
    });
    all.get(name).unwrap_or_else(|| {
        UNIT.get_or_init(|| Shape {
            kind: "struct".into(),
            ..Shape::default()
        })
    })
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

impl Model {
    pub fn shape(&self, name: &str) -> &Shape {
        self.shapes.get(name).unwrap_or_else(|| primitive(name))
    }

    fn table(&self) -> &(RouteTable, Vec<String>) {
        self.table.get_or_init(|| {
            let mut names = Vec::new();
            let mut routes = Vec::new();
            for (name, op) in &self.ops {
                let id = OpId(u16::try_from(names.len()).unwrap_or(u16::MAX));
                names.push(name.clone());
                for r in &op.routes {
                    let matcher = match (&r.target, &r.action, &r.method, &r.path) {
                        (Some(t), ..) => RouteMatch::Target(leak(t)),
                        (_, Some(a), ..) => RouteMatch::QueryAction(leak(a)),
                        (_, _, Some(m), Some(p)) => RouteMatch::Rest {
                            method: leak(m),
                            path: leak(p),
                            query: Box::leak(r.query.iter().map(|q| leak(q)).collect()),
                        },
                        _ => continue,
                    };
                    routes.push(Route { op: id, matcher });
                }
            }
            let table = RouteTable {
                case_insensitive: self.cloud == "azure",
                routes: Box::leak(routes.into_boxed_slice()),
            };
            (table, names)
        })
    }

    /// The operation a request addresses, and its path parameters.
    pub fn route(&self, req: &RouteRequest<'_>) -> Option<(&str, Vec<(String, String)>)> {
        let (table, names) = self.table();
        let hit = table.find(req)?;
        let name = names.get(usize::from(hit.op.0))?;
        Some((name, hit.params))
    }

    /// The `{label}` values of the host pattern `host` matches.
    pub fn match_host(&self, host: &str) -> Option<BTreeMap<String, String>> {
        self.hosts.iter().find_map(|p| match_host(p, host))
    }
}

fn label_ok(label: &str, value: &str) -> bool {
    match label {
        "region" => is_region(value),
        _ => {
            !value.is_empty()
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        }
    }
}

/// `us-east-1`, `eu-frankfurt-1`, `us-south`. A closed list: what passes is written as it is.
pub fn is_region(s: &str) -> bool {
    const AREAS: &[&str] = &[
        "us", "eu", "ap", "ca", "sa", "me", "af", "il", "mx", "uk", "jp", "au", "br", "cn", "in",
    ];
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() < 2 {
        return false;
    }
    let number = parts
        .last()
        .is_some_and(|p| !p.is_empty() && p.len() <= 2 && p.chars().all(|c| c.is_ascii_digit()));
    let words = &parts[1..parts.len() - usize::from(number)];
    AREAS.contains(&parts[0])
        && !words.is_empty()
        && words.len() <= 2
        && words.iter().all(|w| {
            matches!(
                *w,
                "east"
                    | "west"
                    | "north"
                    | "south"
                    | "central"
                    | "northeast"
                    | "southeast"
                    | "northwest"
                    | "southwest"
                    | "gov"
                    | "ashburn"
                    | "phoenix"
                    | "frankfurt"
                    | "london"
                    | "tokyo"
                    | "sydney"
                    | "mumbai"
                    | "toronto"
                    | "montreal"
                    | "sanjose"
                    | "chicago"
                    | "saopaulo"
                    | "vinhedo"
                    | "santiago"
                    | "amsterdam"
                    | "zurich"
                    | "madrid"
                    | "milan"
                    | "paris"
                    | "marseille"
                    | "stockholm"
                    | "cardiff"
                    | "newport"
                    | "osaka"
                    | "seoul"
                    | "chuncheon"
                    | "singapore"
                    | "melbourne"
                    | "hyderabad"
                    | "jerusalem"
                    | "jeddah"
                    | "dubai"
                    | "abudhabi"
                    | "johannesburg"
                    | "queretaro"
                    | "monterrey"
                    | "de"
                    | "gb"
                    | "es"
            )
        })
}

fn match_host(pattern: &str, host: &str) -> Option<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let mut want: Vec<&str> = pattern.split('.').collect();
    let mut have: Vec<&str> = host.split('.').collect();
    while let Some(w) = want.pop() {
        let name = w.strip_prefix('{').and_then(|w| w.strip_suffix('}'));
        match name {
            // A leading label takes what is left: bucket names may hold dots.
            Some(name) if want.is_empty() => {
                let rest = have.join(".");
                have.clear();
                if !label_ok(name, &rest) {
                    return None;
                }
                out.insert(name.to_string(), rest);
            }
            Some(name) => {
                let value = have.pop()?;
                if !label_ok(name, value) {
                    return None;
                }
                out.insert(name.to_string(), value.to_string());
            }
            None => {
                if !have.pop()?.eq_ignore_ascii_case(w) {
                    return None;
                }
            }
        }
    }
    have.is_empty().then_some(out)
}

/// Every generated model.
pub fn all() -> Result<&'static [Model], String> {
    static ALL: OnceLock<Result<Vec<Model>, String>> = OnceLock::new();
    ALL.get_or_init(|| {
        crate::generated::MODELS
            .iter()
            .map(|text| serde_json::from_str(text).map_err(|e| format!("bad model: {e}")))
            .collect()
    })
    .as_deref()
    .map_err(Clone::clone)
}

pub fn find(cloud: &str, service: &str) -> Option<&'static Model> {
    all()
        .ok()?
        .iter()
        .find(|m| m.cloud == cloud && m.service == service)
}

/// The service of `cloud` that `host` belongs to. Only these hosts are read by the proxy.
pub fn for_host(cloud: &str, host: &str) -> Option<&'static Model> {
    all()
        .ok()?
        .iter()
        .filter(|m| m.cloud == cloud)
        .find(|m| m.match_host(host).is_some())
}
