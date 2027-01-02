//! The part of the search query language MCLE reads: words, and `field:value` or `field=value`
//! terms, joined by `AND`.

use mcle_cloud_gcp::aip::invalid;
use mcle_sdk::CloudError;
use serde_json::Value;

const FIELDS: [&str; 7] = [
    "name",
    "displayName",
    "description",
    "location",
    "state",
    "project",
    "assetType",
];

#[derive(Debug, PartialEq)]
pub(crate) struct Term {
    /// `None` for a bare word, which any field may contain.
    field: Option<String>,
    exact: bool,
    value: String,
}

pub(crate) fn parse(query: &str) -> Result<Vec<Term>, CloudError> {
    let unsupported = || {
        invalid(format!(
            "MCLE supports queries of words and `field:value` or `field=value` terms joined by \
             AND, on {} and labels, not {query:?}.",
            FIELDS.join(", ")
        ))
    };
    if query.contains(['(', ')', '"', '<', '>', '!']) {
        return Err(unsupported());
    }
    let mut terms = Vec::new();
    for word in query.split_whitespace() {
        if word == "AND" {
            continue;
        }
        if word == "OR" || word == "NOT" || word.starts_with('-') {
            return Err(unsupported());
        }
        let (field, exact, value) = match word.find([':', '=']) {
            Some(at) => (
                Some(&word[..at]),
                word[at..].starts_with('='),
                &word[at + 1..],
            ),
            None => (None, false, word),
        };
        let known =
            field.is_none_or(|f| FIELDS.contains(&f) || f == "labels" || f.starts_with("labels."));
        // `*` alone asks for the field to be there; elsewhere only a trailing one is read.
        let stars = value.trim_end_matches('*');
        if !known || value.is_empty() || stars.contains('*') {
            return Err(unsupported());
        }
        terms.push(Term {
            field: field.map(str::to_string),
            exact,
            value: value.to_lowercase(),
        });
    }
    Ok(terms)
}

fn holds(found: &str, term: &Term) -> bool {
    let found = found.to_lowercase();
    match term.value.strip_suffix('*') {
        Some("") => true,
        Some(start) => {
            found
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word.starts_with(start))
                || found.starts_with(start)
        }
        None if term.exact => found == term.value,
        None => found.contains(&term.value),
    }
}

/// Every string of `v`, and the keys of its maps.
fn anywhere(v: &Value, term: &Term) -> bool {
    match v {
        Value::String(s) => holds(s, term),
        Value::Array(a) => a.iter().any(|v| anywhere(v, term)),
        Value::Object(o) => o.iter().any(|(k, v)| holds(k, term) || anywhere(v, term)),
        _ => false,
    }
}

pub(crate) fn matches(terms: &[Term], result: &Value) -> bool {
    terms.iter().all(|term| match term.field.as_deref() {
        None => anywhere(result, term),
        Some("labels") => anywhere(&result["labels"], term),
        Some(field) => {
            let found = match field.strip_prefix("labels.") {
                Some(key) => &result["labels"][key],
                None => &result[field],
            };
            found.as_str().is_some_and(|f| holds(f, term))
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn terms_are_joined_by_and_and_others_are_refused() {
        let asset = json!({"name": "//a/projects/p/topics/orders-eu", "location": "global",
            "labels": {"env": "prod"}});
        for yes in [
            "orders",
            "name:orders",
            "labels.env=prod AND location:glob*",
            "labels:env",
        ] {
            assert!(matches(&parse(yes).unwrap(), &asset), "{yes}");
        }
        for no in ["name=orders", "labels.env=pro", "labels.team:*", "payments"] {
            assert!(!matches(&parse(no).unwrap(), &asset), "{no}");
        }
        for bad in ["a OR b", "NOT a", "-a", "(a)", "kmsKey:x", "name:a*b"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
