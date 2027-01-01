//! API definition files: JSON or YAML. Aliases are refused, so a small document cannot expand
//! into a large one.

use saphyr_parser::{Event, Parser, ScalarStyle, StrInput};
use serde_json::{json, Map, Value};

const MAX_DEPTH: usize = 64;

fn next<'a>(p: &mut Parser<'a, StrInput<'a>>) -> Result<Event<'a>, String> {
    match p.next_event() {
        Some(Ok((event, _))) => Ok(event),
        Some(Err(e)) => Err(e.to_string()),
        None => Err("unexpected end of document".into()),
    }
}

fn value<'a>(
    p: &mut Parser<'a, StrInput<'a>>,
    first: Event<'a>,
    depth: usize,
) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err("the document is nested too deeply".into());
    }
    Ok(match first {
        Event::Scalar(text, style, _, _) => match style {
            ScalarStyle::Plain => typed(&text),
            _ => json!(text),
        },
        Event::SequenceStart(..) => {
            let mut items = Vec::new();
            loop {
                match next(p)? {
                    Event::SequenceEnd => break,
                    e => items.push(value(p, e, depth + 1)?),
                }
            }
            Value::Array(items)
        }
        Event::MappingStart(..) => {
            let mut map = Map::new();
            loop {
                let key = match next(p)? {
                    Event::MappingEnd => break,
                    Event::Scalar(text, ..) => text.into_owned(),
                    _ => return Err("mapping keys must be strings".into()),
                };
                let e = next(p)?;
                let v = value(p, e, depth + 1)?;
                if map.insert(key.clone(), v).is_some() {
                    return Err(format!("duplicate key {key}"));
                }
            }
            Value::Object(map)
        }
        Event::Alias(_) => return Err("YAML aliases are not allowed".into()),
        _ => return Err("unsupported YAML structure".into()),
    })
}

fn typed(text: &str) -> Value {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        "true" | "True" | "TRUE" => json!(true),
        "false" | "False" | "FALSE" => json!(false),
        _ => serde_json::from_str::<serde_json::Number>(text)
            .map_or_else(|_| json!(text), Value::Number),
    }
}

/// The one document of `source`, which must be an object.
pub fn parse(source: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(source).map_err(|_| "the document is not UTF-8".to_string())?;
    let document = match serde_json::from_str::<Value>(text) {
        Ok(v) => v,
        Err(_) => {
            let mut p = Parser::new_from_str(text);
            let mut document = None;
            loop {
                match next(&mut p)? {
                    Event::StreamStart | Event::DocumentStart(_) | Event::DocumentEnd => {}
                    Event::StreamEnd => break,
                    _ if document.is_some() => return Err("only one document is allowed".into()),
                    e => document = Some(value(&mut p, e, 0)?),
                }
            }
            document.unwrap_or(Value::Null)
        }
    };
    match document.is_object() {
        true => Ok(document),
        false => Err("the document is not an object".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_json_and_yaml() {
        assert_eq!(parse(br#"{"a": 1}"#), Ok(json!({"a": 1})));
        assert_eq!(
            parse(b"a: 1\nb: ['200', yes]\n"),
            Ok(json!({"a": 1, "b": ["200", "yes"]}))
        );
        assert!(parse(b"a: &x 1\nb: *x\n").is_err());
        assert!(parse(b"- 1\n").is_err());
    }
}
