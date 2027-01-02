//! YAML templates, as CloudFormation reads them: short-form functions (`!Ref`, `!Sub`, …) and
//! no aliases, so a small document cannot expand into a large one.

use saphyr_parser::{Event, Parser, ScalarStyle, Tag};
use serde_json::{json, Map, Value};

const MAX_DEPTH: usize = 64;

/// Short-form tags and whether the long form is an `Fn::` function.
const FUNCTIONS: &[&str] = &[
    "And",
    "Base64",
    "Cidr",
    "Contains",
    "Equals",
    "FindInMap",
    "GetAtt",
    "GetAZs",
    "If",
    "ImportValue",
    "Join",
    "Length",
    "Not",
    "Or",
    "Select",
    "Split",
    "Sub",
    "ToJsonString",
    "Transform",
];

struct Reader<'a> {
    events: Parser<'a, saphyr_parser::StrInput<'a>>,
}

impl<'a> Reader<'a> {
    fn next(&mut self) -> Result<Event<'a>, String> {
        match self.events.next_event() {
            Some(Ok((event, _))) => Ok(event),
            Some(Err(e)) => Err(e.to_string()),
            None => Err("unexpected end of document".into()),
        }
    }

    fn value(&mut self, first: Event<'a>, depth: usize) -> Result<Value, String> {
        if depth > MAX_DEPTH {
            return Err("the document is nested too deeply".into());
        }
        match first {
            Event::Scalar(text, style, _, tag) => scalar(&text, style, tag.as_deref()),
            Event::SequenceStart(_, tag) => {
                let mut items = Vec::new();
                loop {
                    match self.next()? {
                        Event::SequenceEnd => break,
                        e => items.push(self.value(e, depth + 1)?),
                    }
                }
                tagged(tag.as_deref(), Value::Array(items))
            }
            Event::MappingStart(_, tag) => {
                let mut map = Map::new();
                loop {
                    let key = match self.next()? {
                        Event::MappingEnd => break,
                        Event::Scalar(text, _, _, None) => text.into_owned(),
                        _ => return Err("mapping keys must be plain strings".into()),
                    };
                    let e = self.next()?;
                    let value = self.value(e, depth + 1)?;
                    if map.insert(key.clone(), value).is_some() {
                        return Err(format!("duplicate key {key}"));
                    }
                }
                tagged(tag.as_deref(), Value::Object(map))
            }
            Event::Alias(_) => Err("YAML aliases are not allowed".into()),
            _ => Err("unsupported YAML structure".into()),
        }
    }
}

/// `!Name` as the long form it stands for; core `!!` tags only restate the node's type.
fn tagged(tag: Option<&Tag>, value: Value) -> Result<Value, String> {
    let Some(tag) = tag.filter(|t| !t.is_yaml_core_schema()) else {
        return Ok(value);
    };
    let name = tag.suffix.as_str();
    if tag.handle != "!" {
        return Err(format!("unsupported tag {}{name}", tag.handle));
    }
    Ok(match name {
        "Ref" | "Condition" => json!({ name: value }),
        "GetAtt" => match value.as_str().and_then(|s| s.split_once('.')) {
            Some((resource, attribute)) => json!({"Fn::GetAtt": [resource, attribute]}),
            None => json!({ "Fn::GetAtt": value }),
        },
        _ if FUNCTIONS.contains(&name) => json!({ format!("Fn::{name}"): value }),
        _ => return Err(format!("unsupported tag !{name}")),
    })
}

fn scalar(text: &str, style: ScalarStyle, tag: Option<&Tag>) -> Result<Value, String> {
    if let Some(t) = tag {
        return if t.is_yaml_core_schema() && t.suffix != "str" {
            Ok(typed(text))
        } else {
            tagged(tag, json!(text))
        };
    }
    Ok(match style {
        ScalarStyle::Plain => typed(text),
        _ => json!(text),
    })
}

/// A plain scalar. Numbers count only when writing them back gives the same text, so that
/// account ids and versions such as `1.10` stay strings.
fn typed(text: &str) -> Value {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        "true" | "True" | "TRUE" => json!(true),
        "false" | "False" | "FALSE" => json!(false),
        _ => serde_json::from_str::<serde_json::Number>(text)
            .ok()
            .filter(|n| n.to_string() == text)
            .map_or_else(|| json!(text), Value::Number),
    }
}

pub fn parse(source: &str) -> Result<Value, String> {
    let mut r = Reader {
        events: Parser::new_from_str(source),
    };
    let mut document = None;
    loop {
        match r.next()? {
            Event::StreamStart | Event::DocumentStart(_) | Event::DocumentEnd => {}
            Event::StreamEnd => break,
            _ if document.is_some() => return Err("only one document is allowed".into()),
            e => document = Some(r.value(e, 0)?),
        }
    }
    Ok(document.unwrap_or(Value::Null))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::parse;
    use serde_json::json;

    #[test]
    fn reads_short_forms_and_keeps_ambiguous_scalars_as_text() {
        let v = parse(
            "a: !Ref X\nb: !GetAtt R.Out.Put\nc: !Sub '${A}'\nd: !If [C, 1, !Ref 'AWS::NoValue']\n\
             e: 2010-09-09\nf: '5'\ng: 012345\nh: 1.10\ni: yes\nj: !Join\n  - ','\n  - [x, y]\n",
        )
        .unwrap();
        assert_eq!(v["a"], json!({"Ref": "X"}));
        assert_eq!(v["b"], json!({"Fn::GetAtt": ["R", "Out.Put"]}));
        assert_eq!(v["c"], json!({"Fn::Sub": "${A}"}));
        assert_eq!(v["d"]["Fn::If"][1], json!(1));
        assert_eq!(v["e"], json!("2010-09-09"));
        assert_eq!(v["f"], json!("5"));
        assert_eq!(v["g"], json!("012345"));
        assert_eq!(v["h"], json!("1.10"));
        assert_eq!(v["i"], json!("yes"));
        assert_eq!(v["j"], json!({"Fn::Join": [",", ["x", "y"]]}));
    }

    #[test]
    fn refuses_what_it_should() {
        assert!(parse("a: &x [1]\nb: *x\n").unwrap_err().contains("aliases"));
        assert!(parse("a: 1\na: 2\n").is_err());
        assert!(parse("a: !Nope 1\n").is_err());
        assert!(parse("a: 1\n---\nb: 2\n").is_err());
        assert!(parse(&format!("{}1{}", "[".repeat(100), "]".repeat(100))).is_err());
    }
}
