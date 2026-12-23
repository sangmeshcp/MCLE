use mcle_sdk::{Body, OpOutput};
use serde_json::{Map, Value};

/// Deeper than any S3 document; the parsed value is walked and dropped recursively.
const MAX_DEPTH: usize = 64;

/// Parses an XML document into JSON: `{root: members}`. Elements with children become objects,
/// repeated siblings become arrays, text becomes strings; attributes are ignored.
pub fn parse(raw: &[u8]) -> Result<Value, String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(raw);
    let mut stack: Vec<(String, Map<String, Value>, String)> =
        vec![(String::new(), Map::new(), String::new())];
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
                stack.push((name, Map::new(), String::new()));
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
            Event::CData(t) => {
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

fn add(m: &mut Map<String, Value>, k: String, v: Value) {
    match m.get_mut(&k) {
        Some(Value::Array(a)) => a.push(v),
        Some(old) => {
            let prev = old.take();
            *old = Value::Array(vec![prev, v]);
        }
        None => {
            m.insert(k, v);
        }
    }
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Serialises JSON members as XML elements; arrays repeat their element name.
pub fn members(v: &Value) -> String {
    let mut out = String::new();
    if let Value::Object(m) = v {
        for (k, v) in m {
            element(&mut out, k, v);
        }
    }
    out
}

fn element(out: &mut String, name: &str, v: &Value) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| element(out, name, x)),
        Value::Null => {}
        Value::Object(_) => out.push_str(&format!("<{name}>{}</{name}>", members(v))),
        Value::String(s) => out.push_str(&format!("<{name}>{}</{name}>", escape(s))),
        other => out.push_str(&format!("<{name}>{other}</{name}>")),
    }
}

/// An XML response whose root element wraps `body`'s members.
pub fn output(status: u16, root: &str, body: &Value) -> OpOutput {
    // S3 error documents carry no namespace; S3 clients do not find a namespaced `Code`.
    let ns = if root == "Error" {
        ""
    } else {
        " xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\""
    };
    OpOutput {
        status,
        headers: Vec::new(),
        body: Body::Text {
            content_type: "application/xml".into(),
            data: format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><{root}{ns}>{}</{root}>",
                members(body)
            ),
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    #[test]
    fn round_trip() {
        let v = super::parse(
            b"<L xmlns=\"x\"><Rule><ID>a&amp;b</ID></Rule><Rule><ID>c</ID></Rule><E/></L>",
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"L": {"Rule": [{"ID": "a&b"}, {"ID": "c"}], "E": ""}})
        );
        let again = super::parse(format!("<L>{}</L>", super::members(&v["L"])).as_bytes());
        assert_eq!(again.unwrap(), v);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    #[test]
    fn deeply_nested_documents_are_refused() {
        assert!(super::parse("<a>".repeat(100_000).as_bytes()).is_err());
        let ok = format!("{}x{}", "<a>".repeat(64), "</a>".repeat(64));
        assert!(super::parse(ok.as_bytes()).is_ok());
    }
}
