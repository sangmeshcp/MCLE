//! AWS query protocol (`awsQuery`): form-encoded requests, XML responses.

use mcle_sdk::{Body, OpOutput};
use serde_json::{Map, Value};

use crate::xml::{self, escape};

/// Deeper than any AWS input; the tree is built and dropped recursively.
const MAX_DEPTH: usize = 64;

fn insert(node: &mut Value, tokens: &[&str], value: String) {
    let Some((head, rest)) = tokens.split_first() else {
        *node = Value::String(value);
        return;
    };
    if !node.is_object() {
        *node = Value::Object(Map::new());
    }
    if let Some(obj) = node.as_object_mut() {
        let child = obj.entry(head.to_string()).or_insert(Value::Null);
        insert(child, rest, value);
    }
}

/// Rebuilds nested input from flattened query keys:
/// `Tags.member.1.Key=a` → `{"Tags": [{"Key": "a"}]}`; `X.entry.N.key/value` → `{"X": {k: v}}`.
/// `None` when a key is nested too deeply.
pub fn decode(pairs: Vec<(String, String)>) -> Option<Value> {
    let mut root = Value::Object(Map::new());
    for (k, v) in pairs {
        let tokens: Vec<&str> = k
            .split('.')
            .filter(|t| *t != "member" && *t != "entry")
            .take(MAX_DEPTH + 1)
            .collect();
        if tokens.len() > MAX_DEPTH {
            return None;
        }
        insert(&mut root, &tokens, v);
    }
    if let Some(o) = root.as_object_mut() {
        o.values_mut().for_each(lists);
    }
    maps(&mut root);
    Some(root)
}

// Members keyed by list index become a list in index order. Indexes come from the client, so
// they order the members and never size anything.
fn lists(v: &mut Value) {
    let Value::Object(o) = v else { return };
    o.values_mut().for_each(lists);
    let indexed: Option<Vec<usize>> = o.keys().map(|k| k.parse().ok()).collect();
    if let Some(indexes) = indexed {
        let mut items: Vec<(usize, Value)> = indexes
            .into_iter()
            .zip(o.values_mut().map(Value::take))
            .filter(|(i, _)| *i > 0)
            .collect();
        items.sort_by_key(|(i, _)| *i);
        *v = Value::Array(items.into_iter().map(|(_, item)| item).collect());
    }
}

// `X.entry.N.key/value` pairs decode to `[{"key", "value"}]`; turn those into objects.
fn maps(v: &mut Value) {
    match v {
        Value::Array(items) => {
            let is_map = !items.is_empty()
                && items.iter().all(|i| {
                    i.as_object().is_some_and(|o| {
                        o.contains_key("key") && o.keys().all(|k| k == "key" || k == "value")
                    })
                });
            if is_map {
                let m: Map<String, Value> = items
                    .iter_mut()
                    .filter_map(|i| {
                        let k = i.get("key")?.as_str()?.to_string();
                        Some((
                            k,
                            i.get_mut("value").map(Value::take).unwrap_or(Value::Null),
                        ))
                    })
                    .collect();
                *v = Value::Object(m);
            } else {
                items.iter_mut().for_each(maps);
            }
        }
        Value::Object(o) => o.values_mut().for_each(maps),
        _ => {}
    }
}

/// Renders `<{op}Response xmlns=ns><{op}Result>…</{op}Result><ResponseMetadata>…`.
pub fn render(op: &str, xmlns: &str, request_id: &str, result: &Value) -> OpOutput {
    let style = xml::Style {
        default_item: "member",
        hint: &|_| None,
        rename: xml::same,
        wire: false,
    };
    render_with(op, xmlns, request_id, result, &style)
}

pub fn render_with(
    op: &str,
    xmlns: &str,
    request_id: &str,
    result: &Value,
    style: &xml::Style<'_>,
) -> OpOutput {
    let mut out = format!("<{op}Response xmlns=\"{}\">", escape(xmlns));
    // botocore requires the result element whenever the op declares an output, even an empty one.
    out.push_str(&format!(
        "<{op}Result>{}</{op}Result>",
        xml::members_of(op, result, style)
    ));
    out.push_str(&format!(
        "<ResponseMetadata><RequestId>{}</RequestId></ResponseMetadata></{op}Response>",
        escape(request_id)
    ));
    xml_output(200, out)
}

/// ec2Query: `<{op}Response xmlns=ns><requestId>…</requestId>{members}</{op}Response>`.
pub fn render_ec2(
    op: &str,
    xmlns: &str,
    request_id: &str,
    result: &Value,
    style: &xml::Style<'_>,
) -> OpOutput {
    xml_output(
        200,
        format!(
            "<{op}Response xmlns=\"{}\"><requestId>{}</requestId>{}</{op}Response>",
            escape(xmlns),
            escape(request_id),
            xml::members_of(op, result, style)
        ),
    )
}

pub fn xml_output(status: u16, data: String) -> OpOutput {
    OpOutput {
        status,
        headers: vec![],
        body: Body::Text {
            content_type: "text/xml".into(),
            data,
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_nested_query_keys() {
        let pairs = vec![
            ("Action".into(), "AssumeRole".into()),
            ("RoleArn".into(), "arn:aws:iam::1:role/r".into()),
            ("Tags.member.1.Key".into(), "a".into()),
            ("Tags.member.1.Value".into(), "1".into()),
            ("Tags.member.2.Key".into(), "b".into()),
            ("Attributes.entry.1.key".into(), "k".into()),
            ("Attributes.entry.1.value".into(), "v".into()),
        ];
        assert_eq!(
            decode(pairs).unwrap(),
            json!({
                "Action": "AssumeRole",
                "RoleArn": "arn:aws:iam::1:role/r",
                "Tags": [{"Key": "a", "Value": "1"}, {"Key": "b"}],
                "Attributes": {"k": "v"}
            })
        );
    }

    #[test]
    fn indexes_order_members_and_allocate_nothing() {
        let pairs = |keys: &[&str]| {
            keys.iter()
                .map(|k| (k.to_string(), k.to_string()))
                .collect()
        };
        assert_eq!(
            decode(pairs(&[
                "L.member.18446744073709551615",
                "L.member.10",
                "L.member.2"
            ])),
            Some(json!({"L": ["L.member.2", "L.member.10", "L.member.18446744073709551615"]}))
        );
        assert_eq!(decode(pairs(&[&"a.".repeat(100_000)])), None);
    }

    #[test]
    fn renders_result_envelope() {
        let out = render(
            "GetCallerIdentity",
            "https://sts.amazonaws.com/doc/2011-06-15/",
            "r1",
            &json!({"Account": "1", "Arn": "a<b", "List": ["x", "y"]}),
        );
        let Body::Text { data, .. } = out.body else {
            panic!()
        };
        assert_eq!(data, "<GetCallerIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\"><GetCallerIdentityResult><Account>1</Account><Arn>a&lt;b</Arn><List><member>x</member><member>y</member></List></GetCallerIdentityResult><ResponseMetadata><RequestId>r1</RequestId></ResponseMetadata></GetCallerIdentityResponse>");
        let Body::Text { data, .. } = render("Noop", "ns", "r2", &json!({})).body else {
            panic!()
        };
        assert!(data.contains("<NoopResult></NoopResult>"));
    }
}
