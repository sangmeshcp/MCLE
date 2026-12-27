//! The checks an operation's declared permissions come to for one request (RFC 0018).

use mcle_sdk::io::{walk, Found};
use mcle_sdk::util::percent_decode;
use mcle_sdk::{Check, OpInput, Permission, Scope};
use serde_json::Value;
use std::collections::HashSet;

/// Distinct resources one request may be checked on, above any API's own list limit.
pub(crate) const MAX_RESOURCES: usize = 200;

/// One check: `permission.action` on `resource`, with its context.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Needed {
    pub permission: &'static Permission,
    pub resource: Option<String>,
    /// The permission's condition keys, with `{name}` values read from the request.
    pub context: Vec<(&'static str, String)>,
}

/// The request names more resources than [`MAX_RESOURCES`].
#[derive(Debug)]
pub(crate) struct TooMany;

struct Placeholder<'a> {
    key: &'a str,
    /// `key` up to and including its last `[]` or `{}`; empty when it has none.
    fan: &'a str,
}

/// The literals around the placeholders of a template: one more literal than placeholders.
fn parse(template: &str) -> (Vec<&str>, Vec<Placeholder<'_>>) {
    let (mut literals, mut holes) = (Vec::new(), Vec::new());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        // `{}` inside a placeholder belongs to its path.
        let mut depth = 0usize;
        let close = rest[open..].char_indices().find_map(|(i, c)| {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(open + i)
        });
        let Some(close) = close else { break };
        let key = &rest[open + 1..close];
        let fan_end = key.rfind("[]").max(key.rfind("{}")).map_or(0, |at| at + 2);
        literals.push(&rest[..open]);
        holes.push(Placeholder {
            key,
            fan: &key[..fan_end],
        });
        rest = &rest[close + 1..];
    }
    literals.push(rest);
    (literals, holes)
}

/// What a request holds for one placeholder: nothing, or one or more candidates, `None` among
/// them standing for a value that cannot be read.
type Values = Vec<Option<String>>;

fn special(key: &str, input: &OpInput, scope: &Scope) -> Option<Values> {
    let one = |v: Option<String>| v.into_iter().map(Some).collect();
    Some(match (key, scope) {
        ("region", Scope::Aws { region, .. }) => vec![Some(region.clone())],
        ("account", Scope::Aws { account, .. }) => vec![Some(account.clone())],
        ("project", Scope::Gcp { project, .. }) => vec![Some(project.clone())],
        ("subscription", Scope::Azure { subscription, .. }) => {
            vec![Some(subscription.to_string())]
        }
        ("host", _) => one(input
            .header("host")
            .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase())),
        // Read exactly as the object stores read it: the version is cut before decoding.
        ("copy-source", _) => one(input.header("x-amz-copy-source").map(|raw| {
            let path = raw.split_once('?').map_or(raw, |(path, _)| path);
            percent_decode(path).trim_start_matches('/').to_string()
        })),
        _ => return None,
    })
}

fn text(found: Found<'_>) -> Option<String> {
    match found {
        Found::Value(Value::String(s)) => Some(s.clone()),
        Found::Key(k) => Some(k.to_string()),
        _ => None,
    }
}

/// The candidates for each placeholder, one row per element when two or more are read from the
/// same list.
fn rows(holes: &[Placeholder<'_>], input: &OpInput, scope: &Scope) -> Vec<Vec<Values>> {
    let whole = |key: &str| special(key, input, scope).unwrap_or_else(|| input.lookup_all(key));
    let mut fanned = holes.iter().filter(|p| !p.fan.is_empty());
    let Some(first) = fanned.next() else {
        return vec![holes.iter().map(|p| whole(p.key)).collect()];
    };
    let fan = first.fan;
    // Lists that do not line up cannot be paired; `xtask ci` refuses such a template.
    if fanned.clone().any(|p| p.fan != fan) {
        return vec![holes.iter().map(|_| vec![None]).collect()];
    }
    if fanned.next().is_none() {
        let fixed: Vec<Values> = holes
            .iter()
            .map(|p| match p.fan.is_empty() {
                true => whole(p.key),
                false => Vec::new(),
            })
            .collect();
        return whole(first.key)
            .into_iter()
            .map(|value| {
                holes
                    .iter()
                    .zip(&fixed)
                    .map(|(p, f)| match p.fan.is_empty() {
                        true => f.clone(),
                        false => vec![value.clone()],
                    })
                    .collect()
            })
            .collect();
    }
    walk(&input.body, fan)
        .into_iter()
        .map(|element| {
            holes
                .iter()
                .map(|p| {
                    let Some(rest) = p.key.strip_prefix(fan).filter(|_| !p.fan.is_empty()) else {
                        return whole(p.key);
                    };
                    match (element, rest.strip_prefix('.')) {
                        (Found::Value(v), Some(path)) => {
                            walk(v, path).into_iter().map(text).collect()
                        }
                        (element, _) => vec![text(element)],
                    }
                })
                .collect()
        })
        .collect()
}

/// The condition keys and values of one check.
type Context = Vec<(&'static str, String)>;

struct Collected {
    out: Vec<Needed>,
    seen: HashSet<(usize, Option<String>, Context)>,
    resources: HashSet<String>,
}

impl Collected {
    fn add(
        &mut self,
        index: usize,
        permission: &'static Permission,
        resource: Option<String>,
        contexts: &[Vec<(&'static str, String)>],
    ) -> Result<(), TooMany> {
        if let Some(r) = &resource {
            if !self.resources.contains(r) {
                if self.resources.len() == MAX_RESOURCES {
                    return Err(TooMany);
                }
                self.resources.insert(r.clone());
            }
        }
        for context in contexts {
            if self.seen.insert((index, resource.clone(), context.clone())) {
                self.out.push(Needed {
                    permission,
                    resource: resource.clone(),
                    context: context.clone(),
                });
            }
        }
        Ok(())
    }
}

/// The condition keys of one check: one set for each combination of values the request holds.
/// A key read from the request is left out when the request has no readable value for it.
fn contexts(
    permission: &Permission,
    input: &OpInput,
    scope: &Scope,
) -> Vec<Vec<(&'static str, String)>> {
    let mut sets = vec![Vec::new()];
    for &(key, value) in permission.context {
        let name = value.strip_prefix('{').and_then(|v| v.strip_suffix('}'));
        let values: Vec<String> = match name {
            Some(name) => special(name, input, scope)
                .unwrap_or_else(|| input.lookup_all(name))
                .into_iter()
                .flatten()
                .collect(),
            None => vec![value.to_string()],
        };
        if values.is_empty() {
            continue;
        }
        sets = sets
            .iter()
            .flat_map(|set: &Vec<(&'static str, String)>| {
                values.iter().map(move |v| {
                    let mut set = set.clone();
                    set.push((key, v.clone()));
                    set
                })
            })
            .take(MAX_RESOURCES + 1)
            .collect();
    }
    sets
}

/// Every check `permissions` comes to for this request.
pub(crate) fn needed(
    permissions: &'static [Permission],
    input: &OpInput,
    scope: &Scope,
) -> Result<Vec<Needed>, TooMany> {
    let mut all = Collected {
        out: Vec::new(),
        seen: HashSet::new(),
        resources: HashSet::new(),
    };
    for (index, permission) in permissions.iter().enumerate() {
        let contexts = contexts(permission, input, scope);
        if permission.resource.is_empty() {
            all.add(index, permission, None, &contexts)?;
            continue;
        }
        let (literals, holes) = parse(permission.resource);
        for row in rows(&holes, input, scope) {
            // What each placeholder may stand for; none when this check does not apply.
            let choices: Vec<Vec<&str>> = row
                .iter()
                .map(|values| match permission.check {
                    Check::Always if values.is_empty() => vec!["*"],
                    Check::Always => values.iter().map(|v| v.as_deref().unwrap_or("*")).collect(),
                    Check::IfSent | Check::DenyOnly => values
                        .iter()
                        .map(|v| v.as_deref().unwrap_or("*"))
                        .filter(|v| !v.is_empty())
                        .collect(),
                })
                .collect();
            if choices.iter().any(Vec::is_empty) {
                continue;
            }
            // Every combination; a placeholder holds several only when a query and a body
            // disagree.
            let mut built = vec![literals[0].to_string()];
            for (values, literal) in choices.iter().zip(&literals[1..]) {
                built = built
                    .iter()
                    .flat_map(|head| values.iter().map(move |v| format!("{head}{v}{literal}")))
                    .take(MAX_RESOURCES + 1)
                    .collect();
            }
            for resource in built {
                all.add(index, permission, Some(resource), &contexts)?;
            }
        }
    }
    Ok(all.out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use mcle_sdk::IamAction;
    use serde_json::json;

    const fn p(resource: &'static str, check: Check) -> Permission {
        Permission {
            action: IamAction("s:Do"),
            resource,
            check,
            context: &[],
        }
    }

    fn scope() -> Scope {
        Scope::Aws {
            account: "1".into(),
            region: "r".into(),
        }
    }

    fn run(permissions: &'static [Permission], input: &OpInput) -> Vec<String> {
        needed(permissions, input, &scope())
            .unwrap()
            .into_iter()
            .map(|n| n.resource.unwrap_or_else(|| "-".into()))
            .collect()
    }

    fn body(body: Value) -> OpInput {
        OpInput {
            body,
            ..OpInput::default()
        }
    }

    #[test]
    fn missing_values_and_wrong_types_never_skip_an_unreadable_check() {
        static ALWAYS: [Permission; 1] = [p("{account}:t/{Name}", Check::Always)];
        static SENT: [Permission; 1] = [p("{Role}", Check::IfSent)];
        static NONE: [Permission; 1] = [p("", Check::Always)];
        assert_eq!(run(&ALWAYS, &body(Value::Null)), ["1:t/*"]);
        assert!(run(&SENT, &body(json!({}))).is_empty());
        assert!(run(&SENT, &body(json!({"Role": ""}))).is_empty());
        assert!(run(&SENT, &body(json!({"Role": null}))).is_empty());
        assert_eq!(run(&SENT, &body(json!({"Role": 7}))), ["*"]);
        assert_eq!(run(&SENT, &body(json!({"Role": {"a": "b"}}))), ["*"]);
        assert_eq!(
            run(&SENT, &body(json!({"Role": "a b for c"}))),
            ["a b for c"]
        );
        assert_eq!(run(&NONE, &body(Value::Null)), ["-"]);
    }

    #[test]
    fn lists_fan_out_and_two_placeholders_pair_per_element() {
        static ONE: [Permission; 1] = [p("{T[].Put.Name}", Check::IfSent)];
        static TWO: [Permission; 1] = [p("{E[].Bucket}/{E[].Key}", Check::IfSent)];
        static KEYS: [Permission; 1] = [p("{Items{}}", Check::IfSent)];
        static VALUES: [Permission; 1] = [p("{T[]{}.Name}", Check::IfSent)];
        let i = body(json!({
            "T": [{"Put": {"Name": "a"}}, {"Put": {"Name": "a"}}, {"Other": {"Name": "b"}}],
            "E": [{"Bucket": "x", "Key": "1"}, {"Bucket": "y", "Key": "2"}, {"Bucket": "z"}],
            "Items": {"k1": [], "k2": []},
        }));
        assert_eq!(run(&ONE, &i), ["a"]);
        assert_eq!(run(&TWO, &i), ["x/1", "y/2"]);
        assert_eq!(run(&KEYS, &i), ["k1", "k2"]);
        assert_eq!(run(&VALUES, &i), ["a", "b"]);
        assert_eq!(
            run(&ONE, &body(json!({"T": {"Put": {"Name": "a"}}}))),
            ["*"]
        );
    }

    #[test]
    fn copy_source_is_the_header_decoded_without_its_version() {
        static SOURCE: [Permission; 1] = [p("{copy-source}", Check::IfSent)];
        let mut i = body(Value::Null);
        assert!(run(&SOURCE, &i).is_empty());
        i.headers = vec![(
            "x-amz-copy-source".into(),
            "/b/dir%2Fk%3Fv?versionId=3".into(),
        )];
        assert_eq!(run(&SOURCE, &i), ["b/dir/k?v"]);
    }

    #[test]
    fn context_values_in_braces_are_read_from_the_request() {
        static SCOPED: [Permission; 1] = [Permission {
            context: &[("s:fixed", "x"), ("s:namespace", "{Namespace}")],
            ..p("", Check::Always)
        }];
        let read = |i: &OpInput| needed(&SCOPED, i, &scope()).unwrap().remove(0).context;
        assert_eq!(
            read(&body(json!({"Namespace": "app"}))),
            [
                ("s:fixed", "x".to_string()),
                ("s:namespace", "app".to_string())
            ]
        );
        assert_eq!(read(&body(json!({}))), [("s:fixed", "x".to_string())]);
    }

    #[test]
    fn too_many_resources_are_refused() {
        static ONE: [Permission; 1] = [p("{T[]}", Check::IfSent)];
        let names: Vec<String> = (0..=MAX_RESOURCES).map(|n| n.to_string()).collect();
        assert!(needed(&ONE, &body(json!({"T": names})), &scope()).is_err());
        let same = vec!["a"; 10_000];
        assert_eq!(run(&ONE, &body(json!({"T": same}))), ["a"]);
    }

    #[test]
    fn deep_values_are_not_followed() {
        static ONE: [Permission; 1] = [p("{T[].Name}", Check::IfSent)];
        let mut deep = json!("x");
        for _ in 0..30_000 {
            deep = Value::Array(vec![deep]);
        }
        // `json!` would serialize, which recurses.
        let i = body(Value::Object(
            [("T".to_string(), deep)].into_iter().collect(),
        ));
        assert_eq!(run(&ONE, &i), ["*"]);
        // Dropping it would recurse.
        std::mem::forget(i);
    }
}
