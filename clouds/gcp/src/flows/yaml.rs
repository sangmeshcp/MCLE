//! Workflow sources are YAML or JSON. Aliases are refused, so a small document cannot expand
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

pub fn parse(source: &str) -> Result<Value, String> {
    let mut p = Parser::new_from_str(source);
    let mut document = None;
    loop {
        match next(&mut p)? {
            Event::StreamStart | Event::DocumentStart(_) | Event::DocumentEnd => {}
            Event::StreamEnd => break,
            _ if document.is_some() => return Err("only one document is allowed".into()),
            e => document = Some(value(&mut p, e, 0)?),
        }
    }
    Ok(document.unwrap_or(Value::Null))
}
