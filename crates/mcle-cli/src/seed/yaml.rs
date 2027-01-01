//! YAML seed documents as JSON values. Anchors and aliases are refused.

use saphyr_parser::{Event, Parser, ScalarStyle, StrInput};
use serde_json::{json, Map, Value};

const MAX_DEPTH: usize = 64;

struct Reader<'a>(Parser<'a, StrInput<'a>>);

impl<'a> Reader<'a> {
    fn next(&mut self) -> Result<Event<'a>, String> {
        match self.0.next_event() {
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
            Event::Scalar(text, ScalarStyle::Plain, _, None) => Ok(typed(&text)),
            Event::Scalar(text, _, _, None) => Ok(json!(text)),
            Event::SequenceStart(_, None) => {
                let mut items = Vec::new();
                loop {
                    match self.next()? {
                        Event::SequenceEnd => return Ok(Value::Array(items)),
                        e => items.push(self.value(e, depth + 1)?),
                    }
                }
            }
            Event::MappingStart(_, None) => {
                let mut map = Map::new();
                loop {
                    let key = match self.next()? {
                        Event::MappingEnd => return Ok(Value::Object(map)),
                        Event::Scalar(text, _, _, None) => text.into_owned(),
                        _ => return Err("mapping keys must be plain strings".into()),
                    };
                    let e = self.next()?;
                    let value = self.value(e, depth + 1)?;
                    if map.insert(key.clone(), value).is_some() {
                        return Err(format!("duplicate key `{key}`"));
                    }
                }
            }
            Event::Alias(_) => Err("YAML aliases are not supported".into()),
            _ => Err("YAML tags are not supported".into()),
        }
    }
}

/// A plain scalar. Numbers count only when writing them back gives the same text, so that
/// account IDs and versions such as `1.10` stay strings.
fn typed(text: &str) -> Value {
    match text {
        "" | "~" | "null" => Value::Null,
        "true" => json!(true),
        "false" => json!(false),
        _ => serde_json::from_str::<serde_json::Number>(text)
            .ok()
            .filter(|n| n.to_string() == text)
            .map_or_else(|| json!(text), Value::Number),
    }
}

pub fn parse(source: &str) -> Result<Value, String> {
    let mut r = Reader(Parser::new_from_str(source));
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
    fn reads_block_and_flow_styles() {
        let v = parse(
            "a: [x, 'y', 3]\nb: {\"Name\": \"n\"}\nc: |\n  one\n\n  # two\nd: 'it''s'\ne: 012345678901\nf: 1.10\n",
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"a": ["x", "y", 3], "b": {"Name": "n"}, "c": "one\n\n# two\n", "d": "it's",
                   "e": "012345678901", "f": "1.10"})
        );
        assert!(parse("").unwrap().is_null());
    }

    #[test]
    fn refuses_what_it_cannot_represent() {
        for bad in [
            "aws:\n  queues:\n    - a\n   bad_indent: 1\n",
            "a: 1\na: 2\n",
            "a: &x 1\nb: *x\n",
            "a: !!binary eA==\n",
            "a: 1\n---\nb: 2\n",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
