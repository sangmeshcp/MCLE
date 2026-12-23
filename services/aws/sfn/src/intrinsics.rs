//! The `States.*` intrinsic functions.

use crate::jsonpath;
use base64::Engine as _;
use serde_json::{json, Value};

/// A parsed argument or call.
#[derive(Debug, Clone, PartialEq)]
pub enum Term {
    Literal(Value),
    Path(String),
    Call(String, Vec<Term>),
}

const NAMES: [(&str, usize, usize); 18] = [
    ("States.Format", 1, usize::MAX),
    ("States.StringToJson", 1, 1),
    ("States.JsonToString", 1, 1),
    ("States.Array", 0, usize::MAX),
    ("States.ArrayPartition", 2, 2),
    ("States.ArrayContains", 2, 2),
    ("States.ArrayRange", 3, 3),
    ("States.ArrayGetItem", 2, 2),
    ("States.ArrayLength", 1, 1),
    ("States.ArrayUnique", 1, 1),
    ("States.Base64Encode", 1, 1),
    ("States.Base64Decode", 1, 1),
    ("States.Hash", 2, 2),
    ("States.JsonMerge", 3, 3),
    ("States.MathRandom", 2, 3),
    ("States.MathAdd", 2, 2),
    ("States.StringSplit", 2, 2),
    ("States.UUID", 0, 0),
];

pub fn parse(text: &str) -> Result<Term, String> {
    let chars: Vec<char> = text.trim().chars().collect();
    let mut i = 0;
    let term = term(&chars, &mut i, 0)?;
    if i != chars.len() || !matches!(term, Term::Call(..)) {
        return Err(format!("invalid intrinsic function {text:?}"));
    }
    Ok(term)
}

fn space(c: &[char], i: &mut usize) {
    while c.get(*i).is_some_and(|c| c.is_whitespace()) {
        *i += 1;
    }
}

fn term(c: &[char], i: &mut usize, depth: u8) -> Result<Term, String> {
    if depth > 10 {
        return Err("intrinsic functions are nested more than 10 deep".into());
    }
    space(c, i);
    match c.get(*i) {
        Some('\'') => {
            *i += 1;
            let mut out = String::new();
            while let Some(&ch) = c.get(*i) {
                *i += 1;
                match ch {
                    '\\' => {
                        let next = *c.get(*i).ok_or("unterminated string")?;
                        *i += 1;
                        // `\{` and `\}` stay escaped for States.Format.
                        if !matches!(next, '\'' | '\\') {
                            out.push('\\');
                        }
                        out.push(next);
                    }
                    '\'' => return Ok(Term::Literal(Value::String(out))),
                    ch => out.push(ch),
                }
            }
            Err("unterminated string".into())
        }
        Some('$') => {
            let start = *i;
            let mut brackets = 0;
            while let Some(&ch) = c.get(*i) {
                match ch {
                    '[' | '(' => brackets += 1,
                    ']' | ')' if brackets > 0 => brackets -= 1,
                    ',' | ')' if brackets == 0 => break,
                    _ => {}
                }
                *i += 1;
            }
            let path: String = c[start..*i].iter().collect();
            let path = path.trim_end().to_string();
            jsonpath::parse(&path)?;
            Ok(Term::Path(path))
        }
        Some(_) => {
            let start = *i;
            while c
                .get(*i)
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'))
            {
                *i += 1;
            }
            let word: String = c[start..*i].iter().collect();
            space(c, i);
            if c.get(*i) != Some(&'(') {
                return serde_json::from_str(&word)
                    .map(Term::Literal)
                    .map_err(|_| format!("invalid argument {word:?}"));
            }
            *i += 1;
            let mut args = Vec::new();
            loop {
                space(c, i);
                if c.get(*i) == Some(&')') {
                    *i += 1;
                    break;
                }
                args.push(term(c, i, depth + 1)?);
                space(c, i);
                match c.get(*i) {
                    Some(',') => *i += 1,
                    Some(')') => {}
                    _ => return Err("expected ',' or ')'".into()),
                }
            }
            let Some((_, min, max)) = NAMES.iter().find(|(n, ..)| *n == word) else {
                return Err(format!("unknown intrinsic function {word}"));
            };
            if args.len() < *min || args.len() > *max {
                return Err(format!("wrong number of arguments for {word}"));
            }
            Ok(Term::Call(word, args))
        }
        None => Err("unexpected end of expression".into()),
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// The longest array an intrinsic builds.
const MAX_ITEMS: i64 = 1000;

/// Runs one function on evaluated arguments. `seed` drives the random ones.
pub fn call(name: &str, args: &[Value], seed: &[u8; 32]) -> Result<Value, String> {
    let string = |i: usize| {
        args.get(i)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("argument {} of {name} must be a string", i + 1))
    };
    let array = |i: usize| {
        args.get(i)
            .and_then(Value::as_array)
            .ok_or_else(|| format!("argument {} of {name} must be an array", i + 1))
    };
    let int = |i: usize| {
        args.get(i)
            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
            .ok_or_else(|| format!("argument {} of {name} must be an integer", i + 1))
    };
    Ok(match name {
        "States.Format" => {
            let template: Vec<char> = string(0)?.chars().collect();
            let (mut out, mut i, mut next) = (String::new(), 0, 1);
            while i < template.len() {
                match (template[i], template.get(i + 1)) {
                    ('\\', Some(&c)) => {
                        out.push(c);
                        i += 1;
                    }
                    ('{', Some('}')) => {
                        let v = args
                            .get(next)
                            .ok_or("too few arguments for States.Format")?;
                        out.push_str(&text(v));
                        next += 1;
                        i += 1;
                    }
                    (c, _) => out.push(c),
                }
                i += 1;
                if out.len() > 262_144 {
                    return Err("result is too large".into());
                }
            }
            if next != args.len() {
                return Err("too many arguments for States.Format".into());
            }
            Value::String(out)
        }
        "States.StringToJson" => serde_json::from_str(string(0)?).map_err(|e| e.to_string())?,
        "States.JsonToString" => Value::String(args[0].to_string()),
        "States.Array" => Value::Array(args.to_vec()),
        "States.ArrayPartition" => {
            let size = usize::try_from(int(1)?)
                .ok()
                .filter(|n| *n > 0)
                .ok_or("chunk size must be a positive integer")?;
            json!(array(0)?.chunks(size).collect::<Vec<_>>())
        }
        "States.ArrayContains" => Value::Bool(array(0)?.contains(&args[1])),
        "States.ArrayRange" => {
            let (from, to, step) = (int(0)?, int(1)?, int(2)?);
            if step == 0 {
                return Err("step must not be zero".into());
            }
            let mut out = Vec::new();
            let mut at = from;
            while (step > 0 && at <= to) || (step < 0 && at >= to) {
                if out.len() as i64 >= MAX_ITEMS {
                    return Err("States.ArrayRange makes at most 1000 items".into());
                }
                out.push(json!(at));
                let Some(n) = at.checked_add(step) else { break };
                at = n;
            }
            Value::Array(out)
        }
        "States.ArrayGetItem" => {
            let a = array(0)?;
            usize::try_from(int(1)?)
                .ok()
                .and_then(|i| a.get(i))
                .ok_or("array index out of bounds")?
                .clone()
        }
        "States.ArrayLength" => json!(array(0)?.len()),
        "States.ArrayUnique" => {
            let mut out: Vec<Value> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for v in array(0)? {
                if seen.insert(v.to_string()) {
                    out.push(v.clone());
                }
            }
            Value::Array(out)
        }
        "States.Base64Encode" => {
            let s = string(0)?;
            if s.len() > 10_000 {
                return Err("input is longer than 10000 characters".into());
            }
            Value::String(base64::engine::general_purpose::STANDARD.encode(s))
        }
        "States.Base64Decode" => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(string(0)?)
                .map_err(|e| e.to_string())?;
            Value::String(String::from_utf8(bytes).map_err(|e| e.to_string())?)
        }
        "States.Hash" => {
            let data = text(&args[0]);
            let digest = |a| ring::digest::digest(a, data.as_bytes()).as_ref().to_vec();
            let bytes = match string(1)? {
                "MD5" => {
                    return Ok(Value::String(mcle_cloud_aws::md5::hex(data.as_bytes())));
                }
                "SHA-1" => digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY),
                "SHA-256" => digest(&ring::digest::SHA256),
                "SHA-384" => digest(&ring::digest::SHA384),
                "SHA-512" => digest(&ring::digest::SHA512),
                other => return Err(format!("unsupported algorithm {other}")),
            };
            Value::String(bytes.iter().map(|b| format!("{b:02x}")).collect())
        }
        "States.JsonMerge" => {
            if args[2] != Value::Bool(false) {
                return Err("only shallow merging (false) is supported".into());
            }
            let object = |i: usize| {
                args[i]
                    .as_object()
                    .ok_or_else(|| "States.JsonMerge merges objects".to_string())
            };
            let mut out = object(0)?.clone();
            out.extend(object(1)?.clone());
            Value::Object(out)
        }
        "States.MathRandom" => {
            let (from, to) = (int(0)?, int(1)?);
            if to <= from {
                return Err("the end must be greater than the start".into());
            }
            let n = match args.get(2) {
                Some(_) => int(2)? as u64,
                None => u64::from_le_bytes(std::array::from_fn(|i| seed[i])),
            };
            // A given seed must repeat the number; mix it so neighbours differ.
            let mixed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(23);
            json!(from + (mixed % (to - from) as u64) as i64)
        }
        "States.MathAdd" => json!(int(0)?.checked_add(int(1)?).ok_or("integer overflow")?),
        "States.StringSplit" => {
            let delimiters: Vec<char> = string(1)?.chars().collect();
            json!(string(0)?
                .split(|c| delimiters.contains(&c))
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>())
        }
        "States.UUID" => {
            let mut b: [u8; 16] = std::array::from_fn(|i| seed[i]);
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
            Value::String(format!(
                "{}-{}-{}-{}-{}",
                &hex[0..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..]
            ))
        }
        other => return Err(format!("unknown intrinsic function {other}")),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn run(name: &str, args: &[Value]) -> Result<Value, String> {
        call(name, args, &[7; 32])
    }

    #[test]
    fn functions() {
        assert_eq!(
            run("States.Format", &[json!("a\\{{}}"), json!({"b": 1})]),
            Ok(json!("a{{\"b\":1}}"))
        );
        assert!(run("States.Format", &[json!("{}")]).is_err());
        assert_eq!(
            run("States.ArrayRange", &[json!(1), json!(9), json!(3)]),
            Ok(json!([1, 4, 7]))
        );
        assert!(run("States.ArrayRange", &[json!(1), json!(5000), json!(1)]).is_err());
        assert_eq!(
            run("States.ArrayUnique", &[json!([1, 2, 1])]),
            Ok(json!([1, 2]))
        );
        assert_eq!(
            run("States.StringSplit", &[json!("a,b;c"), json!(",;")]),
            Ok(json!(["a", "b", "c"]))
        );
        assert_eq!(
            run("States.Hash", &[json!("abc"), json!("SHA-1")]),
            Ok(json!("a9993e364706816aba3e25717850c26c9cd0d89d"))
        );
        assert_eq!(
            run("States.Base64Decode", &[json!("aGk=")]),
            Ok(json!("hi"))
        );
        assert_eq!(
            run("States.MathRandom", &[json!(1), json!(10), json!(42)]),
            run("States.MathRandom", &[json!(1), json!(10), json!(42)])
        );
        assert_eq!(
            run(
                "States.JsonMerge",
                &[json!({"a":1,"b":1}), json!({"b":2}), json!(false)]
            ),
            Ok(json!({"a":1,"b":2}))
        );
        assert!(run("States.ArrayGetItem", &[json!([1]), json!(3)]).is_err());
    }

    #[test]
    fn parsing() {
        assert!(parse("States.Format('it\\'s {}', States.Array($.a, 1, null))").is_ok());
        assert!(parse("States.UUID()").is_ok());
        assert!(parse("States.UUID(1)").is_err());
        assert!(parse("States.Format('open)").is_err());
        assert!(parse("$.a").is_err());
    }
}
