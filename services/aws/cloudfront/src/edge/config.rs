//! What a distribution's configuration says about one request.

use super::http::glob;
use serde_json::Value;

pub(crate) fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

/// Numbers and booleans are strings in a configuration sent as XML.
pub(crate) fn number(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

pub(crate) fn truthy(v: &Value) -> bool {
    v.as_bool() == Some(true) || v.as_str() == Some("true")
}

/// The items of `container.<key>.Items.<item>`.
pub(crate) fn list(container: &Value, key: &str, item: &str) -> Vec<Value> {
    crate::items(&container[key], item)
}

pub(crate) fn strings(container: &Value, key: &str, item: &str) -> Vec<String> {
    list(container, key, item)
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect()
}

/// The first cache behaviour whose path pattern matches, or the default one.
pub(crate) fn behaviour(config: &Value, uri: &str) -> Value {
    let path = uri.strip_prefix('/').unwrap_or(uri);
    crate::items(&config["CacheBehaviors"], "CacheBehavior")
        .into_iter()
        .find(|b| {
            let pattern = text(b, "PathPattern");
            glob(pattern.strip_prefix('/').unwrap_or(pattern), path)
        })
        .unwrap_or_else(|| config["DefaultCacheBehavior"].clone())
}

pub(crate) fn origin(config: &Value, id: &str) -> Option<Value> {
    crate::items(&config["Origins"], "Origin")
        .into_iter()
        .find(|o| o["Id"] == id)
}

pub(crate) fn origin_ids(config: &Value) -> Vec<String> {
    crate::items(&config["Origins"], "Origin")
        .iter()
        .map(|o| text(o, "Id").to_string())
        .collect()
}

/// The origins a target names, and the statuses that send a request to the second one.
pub(crate) struct Target {
    pub origins: Vec<String>,
    pub failover: Vec<u64>,
}

pub(crate) fn target(config: &Value, id: &str) -> Target {
    match crate::items(&config["OriginGroups"], "OriginGroup")
        .into_iter()
        .find(|g| g["Id"] == id)
    {
        Some(group) => Target {
            origins: list(&group, "Members", "OriginGroupMember")
                .iter()
                .map(|m| text(m, "OriginId").to_string())
                .collect(),
            failover: list(&group["FailoverCriteria"], "StatusCodes", "StatusCode")
                .iter()
                .filter_map(number)
                .collect(),
        },
        None => Target {
            origins: vec![id.to_string()],
            failover: Vec::new(),
        },
    }
}

/// Which names of one kind (headers, cookies, query strings) a policy passes on.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Select {
    #[default]
    Nothing,
    Only(Vec<String>),
    Except(Vec<String>),
    All,
}

impl Select {
    pub fn has(&self, name: &str) -> bool {
        match self {
            Select::Nothing => false,
            Select::All => true,
            Select::Only(l) => l.iter().any(|n| n.eq_ignore_ascii_case(name)),
            Select::Except(l) => !l.iter().any(|n| n.eq_ignore_ascii_case(name)),
        }
    }

    /// Whether the policy asks for the CloudFront header `name` by name.
    fn lists(&self, name: &str) -> bool {
        matches!(self, Select::Only(l) if l.iter().any(|n| n.eq_ignore_ascii_case(name)))
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Forward {
    pub headers: Select,
    pub cookies: Select,
    pub query: Select,
    /// CloudFront headers asked for in addition to the viewer's.
    pub cloudfront: Vec<String>,
}

fn select(behaviour: &str, names: Vec<String>) -> Select {
    match behaviour {
        "whitelist" => Select::Only(names),
        "allExcept" => Select::Except(names),
        "all" | "allViewer" | "allViewerAndWhitelistCloudFront" => Select::All,
        _ => Select::Nothing,
    }
}

/// The selection of a cache policy's or origin request policy's `…Config` members.
fn part(config: &Value, section: &str, behaviour: &str, names: &str) -> Select {
    let section = &config[section];
    select(text(section, behaviour), strings(section, names, "Name"))
}

fn of_policy(config: &Value) -> Forward {
    let headers = part(config, "HeadersConfig", "HeaderBehavior", "Headers");
    let mut cloudfront = Vec::new();
    let named = strings(&config["HeadersConfig"], "Headers", "Name");
    if text(&config["HeadersConfig"], "HeaderBehavior") == "allViewerAndWhitelistCloudFront"
        || matches!(headers, Select::Only(_))
    {
        cloudfront = named
            .iter()
            .map(|n| n.to_ascii_lowercase())
            .filter(|n| n.starts_with("cloudfront-"))
            .collect();
    }
    Forward {
        headers,
        cookies: part(config, "CookiesConfig", "CookieBehavior", "Cookies"),
        query: part(
            config,
            "QueryStringsConfig",
            "QueryStringBehavior",
            "QueryStrings",
        ),
        cloudfront,
    }
}

/// The TTLs of a behaviour, and what it forwards as part of the cache key.
pub(crate) struct Caching {
    pub min: u64,
    pub default: u64,
    pub max: u64,
    pub key: Forward,
}

/// `cache_policy` is the `CachePolicyConfig` the behaviour names, null for the legacy settings.
pub(crate) fn caching(behaviour: &Value, cache_policy: &Value) -> Caching {
    let (source, key) = if cache_policy.is_null() {
        (behaviour, legacy(behaviour))
    } else {
        let parameters = &cache_policy["ParametersInCacheKeyAndForwardedToOrigin"];
        (cache_policy, of_policy(parameters))
    };
    let max = number(&source["MaxTTL"]).unwrap_or(31_536_000);
    let min = number(&source["MinTTL"]).unwrap_or(0);
    Caching {
        min,
        default: number(&source["DefaultTTL"])
            .unwrap_or(86_400)
            .clamp(min, max.max(min)),
        max: max.max(min),
        key,
    }
}

fn legacy(behaviour: &Value) -> Forward {
    let values = &behaviour["ForwardedValues"];
    let headers = strings(values, "Headers", "Name");
    let cloudfront = headers
        .iter()
        .map(|n| n.to_ascii_lowercase())
        .filter(|n| n.starts_with("cloudfront-"))
        .collect();
    let cookies = &values["Cookies"];
    let query_keys = strings(values, "QueryStringCacheKeys", "Name");
    Forward {
        headers: if headers.iter().any(|h| h == "*") {
            Select::All
        } else {
            Select::Only(headers)
        },
        cookies: select(
            text(cookies, "Forward"),
            strings(cookies, "WhitelistedNames", "Name"),
        ),
        query: match (truthy(&values["QueryString"]), query_keys.is_empty()) {
            (false, _) => Select::Nothing,
            (true, true) => Select::All,
            (true, false) => Select::Only(query_keys),
        },
        cloudfront,
    }
}

/// What reaches the origin: the cache key's values and the origin request policy's.
pub(crate) struct Origins {
    pub key: Forward,
    pub request: Forward,
}

impl Origins {
    pub fn new(key: Forward, origin_request_policy: &Value) -> Self {
        let request = if origin_request_policy.is_null() {
            Forward::default()
        } else {
            of_policy(origin_request_policy)
        };
        Origins { key, request }
    }
    pub fn header(&self, name: &str) -> bool {
        self.key.headers.has(name) || self.request.headers.has(name)
    }
    pub fn cookie(&self, name: &str) -> bool {
        self.key.cookies.has(name) || self.request.cookies.has(name)
    }
    pub fn query(&self, name: &str) -> bool {
        self.key.query.has(name) || self.request.query.has(name)
    }
    /// Whether the CloudFront header `name` is added to the request.
    pub fn cloudfront_header(&self, name: &str) -> bool {
        [&self.key, &self.request]
            .iter()
            .any(|f| f.cloudfront.iter().any(|n| n == name) || f.headers.lists(name))
    }
}
