//! The part of the search query language MCLE reads.

use mcle_cloud_oci::ocid::invalid;
use mcle_sdk::CloudError;
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Op {
    Is,
    IsNot,
    Like,
}

#[derive(Debug)]
struct Condition {
    field: String,
    op: Op,
    value: String,
}

#[derive(Debug, Default)]
pub(crate) struct Query {
    /// Resource type names in lower case; empty for all.
    pub types: Vec<String>,
    conditions: Vec<Condition>,
    text: Option<String>,
}

const FIELDS: [&str; 6] = [
    "compartmentId",
    "displayName",
    "lifecycleState",
    "identifier",
    "freeformTags.key",
    "freeformTags.value",
];

fn unsupported(query: &str) -> CloudError {
    invalid(format!(
        "MCLE reads `query <types|all> resources [where <condition> && ...]` with conditions on \
         {} using =, != or =~, not {query:?}",
        FIELDS.join(", ")
    ))
}

/// Splits at `&&` outside quotes.
fn conditions(text: &str) -> Vec<&str> {
    let (mut out, mut quote, mut from) = (Vec::new(), None, 0);
    for (at, c) in text.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if text[at..].starts_with("&&") => {
                out.push(&text[from..at]);
                from = at + 2;
            }
            None => {}
        }
    }
    out.push(&text[from..]);
    out
}

fn condition(text: &str, query: &str) -> Result<Condition, CloudError> {
    let text = text.trim();
    let field = FIELDS
        .iter()
        .find(|f| text.starts_with(*f))
        .ok_or_else(|| unsupported(query))?;
    let rest = text[field.len()..].trim_start();
    let (op, rest) = [("=~", Op::Like), ("!=", Op::IsNot), ("=", Op::Is)]
        .into_iter()
        .find_map(|(sign, op)| rest.strip_prefix(sign).map(|r| (op, r.trim())))
        .ok_or_else(|| unsupported(query))?;
    let value = ['\'', '"']
        .into_iter()
        .find_map(|q| {
            rest.strip_prefix(q)?
                .strip_suffix(q)
                .filter(|v| !v.contains(q))
        })
        .ok_or_else(|| unsupported(query))?;
    Ok(Condition {
        field: field.to_string(),
        op,
        value: value.to_string(),
    })
}

pub(crate) fn structured(query: &str) -> Result<Query, CloudError> {
    let mut rest = query.trim();
    let mut word = |expected: Option<&str>| -> Option<&str> {
        let (head, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if expected.is_some_and(|e| !head.eq_ignore_ascii_case(e)) {
            return None;
        }
        rest = tail.trim_start();
        Some(head)
    };
    word(Some("query")).ok_or_else(|| unsupported(query))?;
    let mut types = Vec::new();
    loop {
        let next = word(None).ok_or_else(|| unsupported(query))?;
        if next.is_empty() {
            return Err(unsupported(query));
        }
        if next.eq_ignore_ascii_case("resources") {
            break;
        }
        types.extend(
            next.split(',')
                .filter(|t| !t.is_empty())
                .map(str::to_ascii_lowercase),
        );
    }
    if types.is_empty() {
        return Err(unsupported(query));
    }
    if types == ["all"] {
        types.clear();
    }
    let mut found = Vec::new();
    if !rest.is_empty() {
        word_where(&mut rest).ok_or_else(|| unsupported(query))?;
        let inner = rest
            .strip_prefix('(')
            .and_then(|r| r.strip_suffix(')'))
            .unwrap_or(rest);
        for part in conditions(inner) {
            found.push(condition(part, query)?);
        }
    }
    Ok(Query {
        types,
        conditions: found,
        text: None,
    })
}

fn word_where(rest: &mut &str) -> Option<()> {
    let tail = rest.get(..5).filter(|w| w.eq_ignore_ascii_case("where"))?;
    *rest = rest[tail.len()..].trim_start();
    Some(())
}

pub(crate) fn free_text(text: &str) -> Result<Query, CloudError> {
    if text.trim().is_empty() {
        return Err(invalid("text is required"));
    }
    Ok(Query {
        text: Some(text.trim().to_lowercase()),
        ..Default::default()
    })
}

impl Query {
    pub fn matches(&self, r: &Value) -> bool {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let tags = |of_keys: bool| -> Vec<String> {
            r["freeformTags"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| if of_keys { k.clone() } else { text(v) })
                .collect()
        };
        if let Some(wanted) = &self.text {
            let mut held = vec![text(&r["displayName"]), text(&r["identifier"])];
            held.extend(tags(true));
            held.extend(tags(false));
            return held.iter().any(|h| h.to_lowercase().contains(wanted));
        }
        self.conditions.iter().all(|c| {
            let held = match c.field.as_str() {
                "freeformTags.key" => tags(true),
                "freeformTags.value" => tags(false),
                field => vec![text(&r[field])],
            };
            let like = c.value.to_lowercase();
            match c.op {
                Op::Is => held.contains(&c.value),
                Op::IsNot => !held.contains(&c.value),
                Op::Like => held.iter().any(|h| h.to_lowercase().contains(&like)),
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn conditions_are_all_required() {
        let r = json!({"displayName": "web && api", "lifecycleState": "ACTIVE",
            "freeformTags": {"env": "prod"}});
        let q = "query vcn, subnet resources where (displayName = 'web && api' && \
                 freeformTags.value =~ 'PRO' && lifecycleState != 'DELETED')";
        let parsed = structured(q).unwrap();
        assert_eq!(parsed.types, ["vcn", "subnet"]);
        assert!(parsed.matches(&r));
        assert!(structured("query all resources").unwrap().matches(&r));
        for bad in [
            "query all resources where displayName = 'a' || displayName = 'b'",
            "query all resources sorted by timeCreated",
            "query resources",
            "query all resources where timeCreated > 'now'",
        ] {
            assert!(structured(bad).is_err(), "{bad}");
        }
    }
}
