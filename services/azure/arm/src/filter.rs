//! `$filter`, `$top` and `$skiptoken` of the resource and resource group lists.

use mcle_sdk::{CloudError, OpInput};
use serde_json::{json, Value};

/// A conjunction of `<property> eq '<value>'` terms.
pub struct Filter(Vec<(String, String)>);

fn unsupported(filter: &str) -> CloudError {
    CloudError::invalid(format!(
        "MCLE supports only `eq` terms joined by `and` on name, location, resourceType, \
         resourceGroup, tagName and tagValue; got: {filter}"
    ))
    .with_code("InvalidFilterInQueryString")
}

impl Filter {
    pub fn parse(input: &OpInput) -> Result<Self, CloudError> {
        let Some(filter) = input.query("$filter").filter(|f| !f.trim().is_empty()) else {
            return Ok(Filter(Vec::new()));
        };
        let mut terms = Vec::new();
        let mut rest = filter.trim();
        loop {
            let (key, after) = rest.split_once(' ').ok_or_else(|| unsupported(filter))?;
            let after = after
                .trim_start()
                .strip_prefix("eq ")
                .and_then(|a| a.trim_start().strip_prefix('\''))
                .ok_or_else(|| unsupported(filter))?;
            let (value, after) = after.split_once('\'').ok_or_else(|| unsupported(filter))?;
            let key = key.to_ascii_lowercase();
            if !matches!(
                key.as_str(),
                "name" | "location" | "resourcetype" | "resourcegroup" | "tagname" | "tagvalue"
            ) {
                return Err(unsupported(filter));
            }
            terms.push((key, value.to_string()));
            rest = after.trim_start();
            if rest.is_empty() {
                return Ok(Filter(terms));
            }
            rest = rest
                .strip_prefix("and ")
                .ok_or_else(|| unsupported(filter))?
                .trim_start();
        }
    }

    fn value(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn matches(&self, resource: &Value) -> bool {
        let same = |v: &Value, want: &str| v.as_str().is_some_and(|v| v.eq_ignore_ascii_case(want));
        let tags = resource["tags"].as_object();
        let tagged = match (self.value("tagname"), self.value("tagvalue")) {
            (None, None) => true,
            // Tag names ignore case; values do not.
            (name, value) => tags.is_some_and(|t| {
                t.iter().any(|(k, v)| {
                    name.is_none_or(|n| k.eq_ignore_ascii_case(n))
                        && value.is_none_or(|w| v.as_str() == Some(w))
                })
            }),
        };
        tagged
            && self.0.iter().all(|(key, want)| match key.as_str() {
                "name" => same(&resource["name"], want),
                "location" => same(&resource["location"], want),
                "resourcetype" => same(&resource["type"], want),
                "resourcegroup" => resource["id"].as_str().is_some_and(|id| {
                    id.split('/')
                        .skip_while(|s| !s.eq_ignore_ascii_case("resourceGroups"))
                        .nth(1)
                        .is_some_and(|g| g.eq_ignore_ascii_case(want))
                }),
                _ => true,
            })
    }
}

/// The page of `value` that `$top` and `$skiptoken` ask for, with a `nextLink` for the rest.
pub fn page(value: Vec<Value>, input: &OpInput, base: &str) -> Result<Value, CloudError> {
    let number = |name: &str| match input.query(name) {
        None => Ok(None),
        Some(v) => v.parse::<usize>().map(Some).map_err(|_| {
            CloudError::invalid(format!("Invalid value for {name}: {v}"))
                .with_code("InvalidRequestContent")
        }),
    };
    let skip = number("$skiptoken")?.unwrap_or(0).min(value.len());
    let top = number("$top")?;
    let total = value.len();
    let taken: Vec<Value> = value
        .into_iter()
        .skip(skip)
        .take(top.unwrap_or(usize::MAX))
        .collect();
    let end = skip + taken.len();
    let mut out = json!({ "value": taken });
    if top.is_some_and(|t| t > 0) && end < total {
        let mut query: Vec<String> = input
            .query
            .iter()
            .filter(|(k, _)| k != "$skiptoken")
            .map(|(k, v)| format!("{k}={}", v.replace(' ', "%20")))
            .collect();
        query.push(format!("$skiptoken={end}"));
        out["nextLink"] = json!(format!(
            "{}{}?{}",
            base.trim_end_matches('/'),
            input.path,
            query.join("&")
        ));
    }
    Ok(out)
}
