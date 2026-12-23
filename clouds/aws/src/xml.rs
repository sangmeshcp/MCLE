//! JSON value → XML for the AWS XML protocols, driven by spec-derived hints
//! (`xml.name.*`, `xml.item.*`, `xml.flat.*`, `xml.map.*`; see `xtask` `xml_hints`).

use serde_json::Value;

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Serialization rules for one protocol plus the resource's hints.
pub struct Style<'a> {
    /// Element name for list items without an `xml.item` hint (`member` or `item`).
    pub default_item: &'a str,
    pub hint: &'a dyn Fn(&str) -> Option<&'a str>,
    /// Element name for a member without an `xml.name` hint (ec2Query lower-cases the first letter).
    pub rename: fn(&str) -> String,
    /// Keys are element names and arrays are repeated elements (documents parsed from XML).
    pub wire: bool,
}

pub fn same(s: &str) -> String {
    s.to_string()
}

pub fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_lowercase().chain(c).collect())
        .unwrap_or_default()
}

fn scalar(v: &Value, out: &mut String) {
    match v {
        Value::String(s) => out.push_str(&escape(s)),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        _ => {}
    }
}

/// `@`-prefixed keys of an object, rendered as XML attributes (`{"@xsi:type": "CanonicalUser"}`).
fn attributes(v: &Value) -> String {
    v.as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| {
                    Some(format!(
                        " {}=\"{}\"",
                        k.strip_prefix('@')?,
                        escape(v.as_str()?)
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn element(name: &str, inner: &str, out: &mut String) {
    element_with(name, "", inner, out);
}

fn element_with(name: &str, attrs: &str, inner: &str, out: &mut String) {
    out.push('<');
    out.push_str(name);
    out.push_str(attrs);
    out.push('>');
    out.push_str(inner);
    out.push_str("</");
    out.push_str(name);
    out.push('>');
}

fn value(v: &Value, style: &Style<'_>, out: &mut String) {
    match v {
        Value::Object(m) => {
            for (k, v) in m.iter().filter(|(k, _)| !k.starts_with('@')) {
                member(k, v, style, out);
            }
        }
        Value::Array(items) => {
            for i in items {
                let mut inner = String::new();
                value(i, style, &mut inner);
                element(style.default_item, &inner, out);
            }
        }
        other => scalar(other, out),
    }
}

/// Writes member `key` with value `v`.
pub fn member(key: &str, v: &Value, style: &Style<'_>, out: &mut String) {
    member_as(key, None, v, style, out);
}

fn member_as(key: &str, rename: Option<&str>, v: &Value, style: &Style<'_>, out: &mut String) {
    if v.is_null() {
        return;
    }
    if style.wire {
        match v {
            Value::Array(items) => {
                for i in items {
                    let mut iv = String::new();
                    value(i, style, &mut iv);
                    element_with(key, &attributes(i), &iv, out);
                }
            }
            other => {
                let mut inner = String::new();
                value(other, style, &mut inner);
                element_with(key, &attributes(other), &inner, out);
            }
        }
        return;
    }
    let h = |kind: &str| (style.hint)(&format!("xml.{kind}.{key}"));
    let name = rename
        .or_else(|| h("name"))
        .map(str::to_string)
        .unwrap_or_else(|| (style.rename)(key));
    let flat = h("flat").is_some();
    // XML input parses a list as `{item: [...]}` (or `{item: {...}}` for one element).
    let unwrapped;
    let v = match (v, h("item")) {
        (Value::Object(m), Some(item)) if m.len() == 1 && m.contains_key(item) => {
            unwrapped = match &m[item] {
                Value::Array(a) => Value::Array(a.clone()),
                one => Value::Array(vec![one.clone()]),
            };
            &unwrapped
        }
        _ => v,
    };
    let mut inner = String::new();
    match v {
        Value::Object(m) if h("map").is_some() => {
            for (k, val) in m {
                let mut kv = String::new();
                element("key", &escape(k), &mut kv);
                let mut vv = String::new();
                value(val, style, &mut vv);
                element("value", &vv, &mut kv);
                if flat {
                    element(&name, &kv, out);
                } else {
                    element("entry", &kv, &mut inner);
                }
            }
            if flat {
                return;
            }
        }
        Value::Array(items) => {
            let item = h("item").unwrap_or(style.default_item);
            for i in items {
                let mut iv = String::new();
                value(i, style, &mut iv);
                if flat {
                    element_with(&name, &attributes(i), &iv, out);
                } else {
                    element_with(item, &attributes(i), &iv, &mut inner);
                }
            }
            if flat {
                return;
            }
        }
        other => value(other, style, &mut inner),
    }
    element_with(&name, &attributes(v), &inner, out);
}

/// Encodes the members of `obj` (an object) as sibling elements.
pub fn members(obj: &Value, style: &Style<'_>) -> String {
    members_of("", obj, style)
}

/// Like [`members`], for the output of `op`: `xml.name.{op}.{member}` names its top-level members.
pub fn members_of(op: &str, obj: &Value, style: &Style<'_>) -> String {
    let mut out = String::new();
    if let Some(m) = obj.as_object() {
        for (k, v) in m.iter().filter(|(k, _)| !k.starts_with('@')) {
            let scoped = (style.hint)(&format!("xml.name.{op}.{k}"));
            member_as(k, scoped, v, style, &mut out);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn op_scoped_names_apply_to_top_level_members_only() {
        let hints = |k: &str| match k {
            "xml.name.Addresses" => Some("addressSet"),
            "xml.name.DescribeAddresses.Addresses" => Some("addressesSet"),
            _ => None,
        };
        let style = Style {
            default_item: "item",
            hint: &hints,
            rename: lower_first,
            wire: false,
        };
        let v = json!({"Addresses": [{"Addresses": []}]});
        assert_eq!(
            members_of("DescribeAddresses", &v, &style),
            "<addressesSet><item><addressSet></addressSet></item></addressesSet>"
        );
        assert_eq!(
            members_of("Other", &v, &style),
            "<addressSet><item><addressSet></addressSet></item></addressSet>"
        );
    }

    #[test]
    fn maps_lists_names_and_flattening() {
        let hints = |k: &str| match k {
            "xml.map.Attributes" => Some("1"),
            "xml.name.Vpcs" => Some("vpcSet"),
            "xml.flat.Contents" => Some("1"),
            "xml.item.Buckets" => Some("Bucket"),
            _ => None,
        };
        let style = Style {
            default_item: "member",
            hint: &hints,
            rename: same,
            wire: false,
        };
        let v = json!({
            "Attributes": {"A": "1"},
            "Vpcs": [{"VpcId": "v"}],
            "Contents": [{"Key": "k1"}, {"Key": "k2"}],
            "Buckets": [{"Name": "b"}],
            "Skip": null
        });
        assert_eq!(
            members(&v, &style),
            "<Attributes><entry><key>A</key><value>1</value></entry></Attributes>\
             <Buckets><Bucket><Name>b</Name></Bucket></Buckets>\
             <Contents><Key>k1</Key></Contents><Contents><Key>k2</Key></Contents>\
             <vpcSet><member><VpcId>v</VpcId></member></vpcSet>"
        );
        let ec2 = Style {
            default_item: "item",
            hint: &|_| None,
            rename: lower_first,
            wire: false,
        };
        assert_eq!(
            members(&json!({"VpcId": "v", "Tags": [{"Key": "k"}]}), &ec2),
            "<tags><item><key>k</key></item></tags><vpcId>v</vpcId>"
        );
    }
}

/// Deeper than any AWS document; the parsed value is walked and dropped recursively.
const MAX_DEPTH: usize = 64;

/// Parses an XML document into JSON: `{root: members}`. Elements with children become objects,
/// repeated siblings become arrays, text becomes strings; attributes are ignored.
pub fn parse(raw: &[u8]) -> Result<Value, String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(raw);
    // Each frame: element name, child members, accumulated text.
    let mut stack: Vec<(String, serde_json::Map<String, Value>, String)> =
        vec![(String::new(), serde_json::Map::new(), String::new())];
    let mut buf = Vec::new();
    loop {
        match reader
            .read_event_into(&mut buf)
            .map_err(|e| e.to_string())?
        {
            Event::Start(e) => {
                if stack.len() > MAX_DEPTH {
                    return Err("XML is nested too deeply".into());
                }
                let name = AsRef::<str>::as_ref(&e.local_name()).to_string();
                stack.push((name, serde_json::Map::new(), String::new()));
            }
            Event::Empty(e) => {
                let name = AsRef::<str>::as_ref(&e.local_name()).to_string();
                if let Some(top) = stack.last_mut() {
                    add(&mut top.1, name, Value::String(String::new()));
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.2
                        .push_str(&t.xml_content(quick_xml::XmlVersion::Implicit1_0));
                }
            }
            Event::GeneralRef(r) => {
                let s = match r.resolve_char_ref().ok().flatten() {
                    Some(c) => c.to_string(),
                    None => match AsRef::<str>::as_ref(&*r) {
                        "amp" => "&",
                        "lt" => "<",
                        "gt" => ">",
                        "quot" => "\"",
                        "apos" => "'",
                        _ => "",
                    }
                    .to_string(),
                };
                if let Some(top) = stack.last_mut() {
                    top.2.push_str(&s);
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.2
                        .push_str(&t.xml_content(quick_xml::XmlVersion::Implicit1_0));
                }
            }
            Event::End(_) => {
                let (name, members, text) = stack.pop().ok_or("unbalanced XML")?;
                let v = if members.is_empty() {
                    Value::String(text)
                } else {
                    Value::Object(members)
                };
                let parent = stack.last_mut().ok_or("unbalanced XML")?;
                add(&mut parent.1, name, v);
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    let (_, root, _) = stack.pop().ok_or("empty XML")?;
    Ok(Value::Object(root))
}

fn add(m: &mut serde_json::Map<String, Value>, k: String, v: Value) {
    match m.get_mut(&k) {
        Some(Value::Array(a)) => a.push(v),
        Some(existing) => {
            let first = existing.take();
            *existing = Value::Array(vec![first, v]);
        }
        None => {
            m.insert(k, v);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod parse_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_nested_repeated_and_escaped() {
        let x = br#"<?xml version="1.0"?><Tagging xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><TagSet><Tag><Key>a</Key><Value>1 &amp; 2</Value></Tag><Tag><Key>b</Key><Value/></Tag></TagSet></Tagging>"#;
        assert_eq!(
            parse(x).unwrap(),
            json!({"Tagging": {"TagSet": {"Tag": [{"Key": "a", "Value": "1 & 2"}, {"Key": "b", "Value": ""}]}}})
        );
    }
}

#[cfg(test)]
mod depth_tests {
    #[test]
    fn deeply_nested_documents_are_refused() {
        assert!(super::parse("<a>".repeat(100_000).as_bytes()).is_err());
        let ok = format!("{}x{}", "<a>".repeat(64), "</a>".repeat(64));
        assert!(super::parse(ok.as_bytes()).is_ok());
    }
}
