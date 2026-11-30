//! AWS query protocol (`awsQuery`): form-encoded requests, XML responses.

use mcle_sdk::{Body, OpOutput};
use serde_json::{Map, Value};

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn insert(node: &mut Value, tokens: &[&str], value: String) {
    let Some((head, rest)) = tokens.split_first() else {
        *node = Value::String(value);
        return;
    };
    let child = if let Ok(i) = head.parse::<usize>() {
        if !node.is_array() {
            *node = Value::Array(Vec::new());
        }
        let Some(arr) = node.as_array_mut() else {
            return;
        };
        let Some(idx) = i.checked_sub(1) else { return };
        while arr.len() <= idx {
            arr.push(Value::Null);
        }
        &mut arr[idx]
    } else {
        if !node.is_object() {
            *node = Value::Object(Map::new());
        }
        let Some(obj) = node.as_object_mut() else {
            return;
        };
        obj.entry(head.to_string()).or_insert(Value::Null)
    };
    insert(child, rest, value);
}

/// Rebuilds nested input from flattened query keys:
/// `Tags.member.1.Key=a` → `{"Tags": [{"Key": "a"}]}`; `entry.N.key/value` pairs become
/// `[{"key": .., "value": ..}]`.
pub fn decode(pairs: Vec<(String, String)>) -> Value {
    let mut root = Value::Object(Map::new());
    for (k, v) in pairs {
        let tokens: Vec<&str> = k
            .split('.')
            .filter(|t| *t != "member" && *t != "entry")
            .collect();
        insert(&mut root, &tokens, v);
    }
    root
}

fn encode_value(v: &Value, out: &mut String) {
    match v {
        Value::Null => {}
        Value::String(s) => out.push_str(&escape(s)),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::Array(items) => {
            for i in items {
                out.push_str("<member>");
                encode_value(i, out);
                out.push_str("</member>");
            }
        }
        Value::Object(m) => {
            for (k, v) in m {
                if v.is_null() {
                    continue;
                }
                out.push('<');
                out.push_str(k);
                out.push('>');
                encode_value(v, out);
                out.push_str("</");
                out.push_str(k);
                out.push('>');
            }
        }
    }
}

/// Renders `<{op}Response xmlns=ns><{op}Result>…</{op}Result><ResponseMetadata>…`.
pub fn render(op: &str, xmlns: &str, request_id: &str, result: &Value) -> OpOutput {
    let mut xml = format!("<{op}Response xmlns=\"{}\">", escape(xmlns));
    if !result.is_null() && result.as_object().is_none_or(|o| !o.is_empty()) {
        xml.push_str(&format!("<{op}Result>"));
        encode_value(result, &mut xml);
        xml.push_str(&format!("</{op}Result>"));
    }
    xml.push_str(&format!(
        "<ResponseMetadata><RequestId>{}</RequestId></ResponseMetadata></{op}Response>",
        escape(request_id)
    ));
    OpOutput {
        status: 200,
        headers: vec![],
        body: Body::Text {
            content_type: "text/xml".into(),
            data: xml,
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
            decode(pairs),
            json!({
                "Action": "AssumeRole",
                "RoleArn": "arn:aws:iam::1:role/r",
                "Tags": [{"Key": "a", "Value": "1"}, {"Key": "b"}],
                "Attributes": [{"key": "k", "value": "v"}]
            })
        );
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
        assert!(!data.contains("NoopResult"));
    }
}
