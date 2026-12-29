//! The function library and the type signatures that functions declare.

use super::eval::{append, boolean, Evaluator, Function};
use super::regex::Regex;
use super::value::{Arr, Val};
use super::{datetime, numfmt, Error, Extensions};
use base64::Engine as _;
use std::collections::HashMap;
use std::rc::Rc;

type Run = fn(&mut Evaluator, Vec<Val>, &Val) -> Result<Val, Error>;

pub struct Builtin {
    pub name: &'static str,
    pub signature: &'static str,
    /// Arguments a higher-order function may pass.
    pub arity: usize,
    pub run: Run,
}

#[derive(Debug, Clone)]
struct Param {
    types: String,
    subtype: Option<char>,
    optional: bool,
    many: bool,
    /// Takes the context when the argument is missing.
    context: bool,
}

#[derive(Debug, Clone)]
pub struct Signature(Vec<Param>);

fn symbol(v: &Val) -> char {
    match v {
        Val::Undef => 'm',
        Val::Null => 'l',
        Val::Bool(_) => 'b',
        Val::Num(_) => 'n',
        Val::Str(_) => 's',
        Val::Arr(_) => 'a',
        Val::Obj(_) => 'o',
        Val::Func(_) => 'f',
    }
}

impl Param {
    fn accepts(&self, s: char) -> bool {
        self.types.chars().any(|t| match t {
            'x' => true,
            'a' => true,
            'f' => s == 'f',
            'j' => "asnbl om".contains(s),
            'u' => "bnsl m".contains(s),
            t => s == t || s == 'm',
        })
    }
}

impl Signature {
    pub fn parse(text: &str) -> Result<Signature, Error> {
        let bad = || Error::new("S0401", format!("invalid function signature {text}"));
        let mut chars = text.strip_prefix('<').ok_or_else(bad)?.chars().peekable();
        let mut params: Vec<Param> = Vec::new();
        while let Some(c) = chars.next() {
            let types = match c {
                ':' | '>' => break,
                's' | 'n' | 'b' | 'l' | 'a' | 'o' | 'f' | 'j' | 'x' | 'u' => c.to_string(),
                '(' => {
                    let choice: String = chars.by_ref().take_while(|c| *c != ')').collect();
                    if choice.contains('<') {
                        return Err(Error::new("S0402", "a choice cannot have a subtype"));
                    }
                    choice
                }
                '?' => {
                    params.last_mut().ok_or_else(bad)?.optional = true;
                    continue;
                }
                '-' => {
                    params.last_mut().ok_or_else(bad)?.context = true;
                    continue;
                }
                '+' => {
                    params.last_mut().ok_or_else(bad)?.many = true;
                    continue;
                }
                '<' => {
                    let p = params.last_mut().ok_or_else(bad)?;
                    if p.types != "a" && p.types != "f" {
                        return Err(Error::new("S0401", "only a and f take a subtype"));
                    }
                    let mut depth = 1;
                    let mut inner = String::new();
                    for c in chars.by_ref() {
                        depth += i32::from(c == '<') - i32::from(c == '>');
                        if depth == 0 {
                            break;
                        }
                        inner.push(c);
                    }
                    p.subtype = inner.chars().next();
                    continue;
                }
                _ => return Err(bad()),
            };
            if params.len() >= 16 {
                return Err(bad());
            }
            params.push(Param {
                types,
                subtype: None,
                optional: false,
                many: false,
                context: false,
            });
        }
        Ok(Signature(params))
    }

    /// How many arguments each parameter takes, preferring to take them.
    fn assign(
        &self,
        p: usize,
        a: usize,
        args: &[Val],
        out: &mut Vec<usize>,
        fuel: &mut u32,
    ) -> bool {
        if *fuel == 0 {
            return false;
        }
        *fuel -= 1;
        let Some(param) = self.0.get(p) else {
            return a == args.len();
        };
        let mut most = 0;
        while a + most < args.len()
            && (param.many || most == 0)
            && param.accepts(symbol(&args[a + most]))
        {
            most += 1;
        }
        let least = usize::from(!(param.optional || param.context));
        for n in (least..=most).rev() {
            out.push(n);
            if self.assign(p + 1, a + n, args, out, fuel) {
                return true;
            }
            out.pop();
        }
        false
    }

    pub fn validate(&self, args: Vec<Val>, context: &Val, name: &str) -> Result<Vec<Val>, Error> {
        let mut counts = Vec::new();
        if !self.assign(0, 0, &args, &mut counts, &mut 10_000) {
            return Err(Error::new(
                "T0410",
                format!("the arguments of {name} do not match its signature"),
            ));
        }
        let mut out = Vec::new();
        let mut at = 0;
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        for (param, n) in self.0.iter().zip(counts) {
            if n == 0 {
                if param.context {
                    if !param.accepts(symbol(context)) {
                        return Err(Error::new(
                            "T0411",
                            format!("the context value cannot be an argument of {name}"),
                        ));
                    }
                    out.push(context.clone());
                } else {
                    out.push(arg(at));
                    at += 1;
                }
                continue;
            }
            for _ in 0..n {
                let mut v = arg(at);
                at += 1;
                if param.types == "a" && !v.is_undef() {
                    if let Some(sub) = param.subtype {
                        if !v.items().iter().all(|i| symbol(i) == sub) {
                            return Err(Error::new(
                                "T0412",
                                format!("{name} needs an array of another type"),
                            ));
                        }
                    }
                    if !matches!(v, Val::Arr(_)) {
                        v = Val::array(vec![v])?;
                    }
                }
                out.push(v);
            }
        }
        Ok(out)
    }
}

fn first(args: &[Val]) -> Val {
    args.first().cloned().unwrap_or_default()
}

fn nth(args: &[Val], i: usize) -> Val {
    args.get(i).cloned().unwrap_or_default()
}

fn text(args: &[Val], i: usize) -> Option<Rc<str>> {
    match args.get(i) {
        Some(Val::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

fn num(args: &[Val], i: usize) -> Option<f64> {
    args.get(i).and_then(Val::as_num)
}

fn finite(n: f64, code: &'static str) -> Result<Val, Error> {
    if n.is_finite() {
        Ok(Val::Num(n))
    } else {
        Err(Error::new(code, "number out of range"))
    }
}

/// A string result, charged to the memory budget.
fn string(ev: &mut Evaluator, s: String) -> Result<Val, Error> {
    ev.charge(s.len() as u64 / 16 + 1)?;
    Ok(Val::str(s))
}

/// A number as JavaScript writes it, with 15 significant digits for fractions.
pub fn number_text(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    let n = if n.fract() == 0.0 {
        n
    } else {
        format!("{n:.14e}").parse().unwrap_or(n)
    };
    if n.abs() >= 1e21 || n.abs() < 1e-6 {
        let s = format!("{n:e}");
        return if s.contains("e-") {
            s
        } else {
            s.replace('e', "e+")
        };
    }
    format!("{n}")
}

/// `$string`; `None` for undefined.
pub fn stringify(v: &Val, pretty: bool) -> Result<Option<String>, Error> {
    Ok(Some(match v {
        Val::Undef => return Ok(None),
        Val::Str(s) => s.to_string(),
        Val::Func(_) => String::new(),
        Val::Num(n) if !n.is_finite() => {
            return Err(Error::new("D3001", "cannot make a string of this number"))
        }
        v => {
            let mut out = String::new();
            write_json(v, pretty, 0, &mut out)?;
            out
        }
    }))
}

fn write_json(v: &Val, pretty: bool, indent: usize, out: &mut String) -> Result<(), Error> {
    if out.len() > 8_000_000 {
        return Err(Error::new("U1001", "the string is too large"));
    }
    let newline = |out: &mut String, depth: usize| {
        if pretty {
            out.push('\n');
            out.extend(std::iter::repeat_n(' ', depth * 2));
        }
    };
    let quoted = |s: &str| serde_json::Value::String(s.to_string()).to_string();
    match v {
        Val::Undef | Val::Null => out.push_str("null"),
        Val::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Val::Num(n) if !n.is_finite() => return Err(Error::new("D1001", "number out of range")),
        Val::Num(n) => out.push_str(&number_text(*n)),
        Val::Str(s) => out.push_str(&quoted(s)),
        Val::Func(_) => out.push_str("\"\""),
        Val::Arr(a) => {
            out.push('[');
            for (i, v) in a.items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, indent + 1);
                write_json(v, pretty, indent + 1, out)?;
            }
            if !a.items.is_empty() {
                newline(out, indent);
            }
            out.push(']');
        }
        Val::Obj(o) => {
            out.push('{');
            let mut n = 0;
            for (k, v) in &o.entries {
                if v.is_undef() {
                    continue;
                }
                if n > 0 {
                    out.push(',');
                }
                n += 1;
                newline(out, indent + 1);
                out.push_str(&quoted(k));
                out.push(':');
                if pretty {
                    out.push(' ');
                }
                write_json(v, pretty, indent + 1, out)?;
            }
            if n > 0 {
                newline(out, indent);
            }
            out.push('}');
        }
    }
    Ok(())
}

fn match_object(
    text: &str,
    m: &super::regex::Match,
    index_key: &str,
) -> Result<Vec<(Rc<str>, Val)>, Error> {
    let groups = m
        .groups
        .iter()
        .map(|g| Val::str(g.map_or("", |(a, b)| &text[a..b])))
        .collect();
    let chars = |byte: usize| Val::Num(text[..byte].chars().count() as f64);
    let mut o = vec![
        (Rc::from("match"), Val::str(&text[m.start..m.end])),
        (Rc::from(index_key), chars(m.start)),
    ];
    if index_key == "start" {
        o.push((Rc::from("end"), chars(m.end)));
    }
    o.push((Rc::from("groups"), Val::array(groups)?));
    Ok(o)
}

/// What a regular expression returns when called as a function.
pub fn regex_match(
    ev: &mut Evaluator,
    re: &Rc<Regex>,
    s: &Rc<str>,
    from: usize,
) -> Result<Val, Error> {
    let Some(m) = ev.regex_find(re, s, from)? else {
        return Ok(Val::Undef);
    };
    if m.start == m.end {
        return Err(Error::new(
            "D1004",
            "the regular expression matches nothing",
        ));
    }
    ev.charge(s.len() as u64 / 16 + 1)?;
    let mut o = match_object(s, &m, "start")?;
    o.push((
        Rc::from("next"),
        Val::Func(Rc::new(Function::RegexNext(re.clone(), s.clone(), m.end))),
    ));
    Val::object(o)
}

/// One occurrence of a pattern in a string, by byte offsets.
struct Found {
    start: usize,
    end: usize,
    groups: Vec<String>,
}

/// The occurrences of a pattern given as a string, a regex or a matcher function.
fn occurrences(
    ev: &mut Evaluator,
    s: &str,
    pattern: &Val,
    limit: usize,
) -> Result<Vec<Found>, Error> {
    let mut out = Vec::new();
    match pattern {
        Val::Str(p) if !p.is_empty() => {
            for (i, _) in s.match_indices(&**p).take(limit) {
                ev.charge(1)?;
                out.push(Found {
                    start: i,
                    end: i + p.len(),
                    groups: Vec::new(),
                });
            }
        }
        Val::Func(f) => {
            if let Function::Regex(re) = &**f {
                let mut from = 0;
                while out.len() < limit {
                    let Some(m) = ev.regex_find(re, s, from)? else {
                        break;
                    };
                    if m.start == m.end {
                        return Err(Error::new(
                            "D1004",
                            "the regular expression matches nothing",
                        ));
                    }
                    ev.charge(1 + m.groups.len() as u64)?;
                    from = m.end;
                    let groups = m.groups.iter();
                    out.push(Found {
                        start: m.start,
                        end: m.end,
                        groups: groups
                            .map(|g| g.map_or(String::new(), |(a, b)| s[a..b].to_string()))
                            .collect(),
                    });
                }
                return Ok(out);
            }
            let mut m = ev.apply(pattern, vec![Val::str(s)], &Val::Undef)?;
            // A matcher reports character positions.
            let byte = |n: Option<f64>| {
                n.map(|n| s.char_indices().nth(n as usize).map_or(s.len(), |c| c.0))
            };
            while out.len() < limit && !m.is_undef() {
                ev.charge(1)?;
                let bad = || Error::new("T1010", "the matcher did not return a match");
                let Val::Obj(o) = &m else { return Err(bad()) };
                let number = |k: &str| o.get(k).and_then(Val::as_num);
                let (Some(start), Some(end)) = (byte(number("start")), byte(number("end"))) else {
                    return Err(bad());
                };
                let groups = o
                    .get("groups")
                    .map(|g| g.items().to_vec())
                    .unwrap_or_default();
                out.push(Found {
                    start,
                    end: end.max(start),
                    groups: groups
                        .iter()
                        .map(|g| g.as_str().unwrap_or_default().to_string())
                        .collect(),
                });
                m = match o.get("next") {
                    Some(f @ Val::Func(_)) => ev.apply(&f.clone(), Vec::new(), &Val::Undef)?,
                    _ => Val::Undef,
                };
            }
        }
        _ => {}
    }
    Ok(out)
}

fn contains(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let Some(s) = text(&args, 0) else {
        return Ok(Val::Undef);
    };
    let p = nth(&args, 1);
    if p.as_str() == Some("") {
        return Ok(Val::Bool(true));
    }
    Ok(Val::Bool(!occurrences(ev, &s, &p, 1)?.is_empty()))
}

fn limit_of(args: &[Val], i: usize, code: &'static str) -> Result<usize, Error> {
    match num(args, i) {
        None => Ok(usize::MAX),
        Some(n) if n < 0.0 => Err(Error::new(code, "the limit must not be negative")),
        Some(n) => Ok(n as usize),
    }
}

fn split(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let Some(s) = text(&args, 0) else {
        return Ok(Val::Undef);
    };
    let p = nth(&args, 1);
    let limit = limit_of(&args, 2, "D3020")?;
    ev.charge(s.len() as u64 / 4 + 1)?;
    let parts: Vec<Val> = if p.as_str() == Some("") {
        s.chars()
            .take(limit)
            .map(|c| Val::str(c.to_string()))
            .collect()
    } else {
        let mut at = 0;
        let mut parts = Vec::new();
        for m in occurrences(ev, &s, &p, usize::MAX)? {
            parts.push(Val::str(&s[at..m.start.max(at)]));
            at = m.end;
        }
        parts.push(Val::str(&s[at..]));
        parts.truncate(limit);
        parts
    };
    Val::array(parts)
}

fn matches(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let Some(s) = text(&args, 0) else {
        return Ok(Val::Undef);
    };
    let limit = limit_of(&args, 2, "D3040")?;
    let mut out = Vec::new();
    for m in occurrences(ev, &s, &nth(&args, 1), limit)? {
        let groups = m.groups.iter().map(Val::str).collect();
        out.push(Val::object(vec![
            (Rc::from("match"), Val::str(&s[m.start..m.end])),
            (
                Rc::from("index"),
                Val::Num(s[..m.start].chars().count() as f64),
            ),
            (Rc::from("groups"), Val::array(groups)?),
        ])?);
    }
    Val::seq(out)
}

/// `$0`, `$1`... in a replacement string.
fn expand(replacement: &str, matched: &str, groups: &[String], out: &mut String) {
    let chars: Vec<char> = replacement.chars().collect();
    let widest = groups.len().to_string().len();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if c != '$' {
            out.push(c);
            continue;
        }
        let mut digits = chars[i..]
            .iter()
            .take(widest)
            .take_while(|c| c.is_ascii_digit())
            .count();
        if digits == 0 {
            out.push('$');
            i += usize::from(chars.get(i) == Some(&'$'));
            continue;
        }
        let value = |n: usize| {
            chars[i..i + n]
                .iter()
                .collect::<String>()
                .parse::<usize>()
                .unwrap_or(0)
        };
        if digits > 1 && value(digits) > groups.len() {
            digits -= 1;
        }
        match value(digits) {
            0 => out.push_str(matched),
            n => out.push_str(groups.get(n - 1).map_or("", String::as_str)),
        }
        i += digits;
    }
}

fn replace(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let Some(s) = text(&args, 0) else {
        return Ok(Val::Undef);
    };
    let pattern = nth(&args, 1);
    if pattern.as_str() == Some("") {
        return Err(Error::new("D3010", "the pattern must not be empty"));
    }
    let replacement = nth(&args, 2);
    let limit = limit_of(&args, 3, "D3011")?;
    let (mut out, mut at) = (String::new(), 0);
    for m in occurrences(ev, &s, &pattern, limit)? {
        out.push_str(&s[at..m.start.max(at)]);
        let matched = &s[m.start..m.end];
        match &replacement {
            Val::Str(r) if pattern.is_func() => expand(r, matched, &m.groups, &mut out),
            Val::Str(r) => out.push_str(r),
            f => {
                let groups = m.groups.iter().map(Val::str).collect();
                let arg = Val::object(vec![
                    (Rc::from("match"), Val::str(matched)),
                    (Rc::from("groups"), Val::array(groups)?),
                ])?;
                match ev.apply(f, vec![arg], &Val::Undef)? {
                    Val::Str(r) => out.push_str(&r),
                    _ => return Err(Error::new("D3012", "the replacement must be a string")),
                }
            }
        }
        ev.charge(out.len() as u64 / 4096 + 1)?;
        if out.len() > 8_000_000 {
            return Err(Error::new("U1001", "the string is too large"));
        }
        at = m.end;
    }
    out.push_str(&s[at..]);
    string(ev, out)
}

/// Applies `f` to the first argument when it is a string.
fn on_text(ev: &mut Evaluator, args: &[Val], f: impl FnOnce(&str) -> String) -> Result<Val, Error> {
    match text(args, 0) {
        Some(s) => string(ev, f(&s)),
        None => Ok(Val::Undef),
    }
}

fn substring(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let start = num(&args, 1).unwrap_or(0.0);
    let length = num(&args, 2);
    on_text(ev, &args, |s| {
        let chars: Vec<char> = s.chars().collect();
        let len = chars.len() as f64;
        let start = start.trunc();
        // As JavaScript's slice: negative positions count from the end.
        let at = |n: f64| (if n < 0.0 { len + n } else { n }).clamp(0.0, len) as usize;
        let from = at(if len + start < 0.0 { 0.0 } else { start });
        let to = match length {
            Some(l) if l <= 0.0 => return String::new(),
            Some(l) if start >= 0.0 => at(start + l.trunc()),
            Some(l) => at((from as f64) + l.trunc()),
            None => chars.len(),
        };
        chars[from..to.max(from)].iter().collect()
    })
}

fn pad(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let Some(s) = text(&args, 0) else {
        return Ok(Val::Undef);
    };
    let width = num(&args, 1).unwrap_or(0.0).trunc();
    let fill = text(&args, 2)
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| Rc::from(" "));
    if width.abs() > 1e6 {
        return Err(Error::new("U1001", "the padded string is too large"));
    }
    let need = (width.abs() as usize).saturating_sub(s.chars().count());
    ev.charge(need as u64 / 4)?;
    let padding: String = fill.chars().cycle().take(need).collect();
    string(
        ev,
        if width > 0.0 {
            format!("{s}{padding}")
        } else {
            format!("{padding}{s}")
        },
    )
}

fn join(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let a = first(&args);
    if a.is_undef() {
        return Ok(Val::Undef);
    }
    let separator = text(&args, 1).unwrap_or_else(|| Rc::from(""));
    let mut out = String::new();
    for (i, v) in a.items().iter().enumerate() {
        if i > 0 {
            out.push_str(&separator);
        }
        out.push_str(v.as_str().unwrap_or_default());
        ev.tick(1)?;
        if out.len() > 8_000_000 {
            return Err(Error::new("U1001", "the string is too large"));
        }
    }
    string(ev, out)
}

fn percent_encode(s: &str, keep: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || keep.contains(b as char) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `decodeURI` leaves the escapes of reserved characters as they are.
fn percent_decode(s: &str, reserved: &str) -> Result<String, Error> {
    let bad = || Error::new("D3140", "malformed URL encoding");
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if b[i] != b'%' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let byte = s
            .get(i + 1..i + 3)
            .and_then(|h| u8::from_str_radix(h, 16).ok())
            .ok_or_else(bad)?;
        if byte.is_ascii() && reserved.contains(byte as char) {
            out.extend_from_slice(&b[i..i + 3]);
        } else {
            out.push(byte);
        }
        i += 3;
    }
    String::from_utf8(out).map_err(|_| bad())
}

const UNRESERVED: &str = "-_.!~*'()";
const URI_RESERVED: &str = ";/?:@&=+$,#";

fn url(
    ev: &mut Evaluator,
    args: &[Val],
    f: impl FnOnce(&str) -> Result<String, Error>,
) -> Result<Val, Error> {
    match text(args, 0) {
        Some(s) => {
            let s = f(&s)?;
            string(ev, s)
        }
        None => Ok(Val::Undef),
    }
}

fn number(_: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    Ok(match first(&args) {
        Val::Bool(b) => Val::Num(f64::from(u8::from(b))),
        Val::Str(s) => {
            let bad = || Error::new("D3030", format!("cannot make a number of {s:?}"));
            let radix = |prefix: &str, radix| {
                s.strip_prefix(prefix)
                    .or_else(|| s.strip_prefix(&prefix.to_uppercase()))
                    .and_then(|d| u64::from_str_radix(d, radix).ok())
            };
            if let Some(n) = radix("0x", 16)
                .or_else(|| radix("0o", 8))
                .or_else(|| radix("0b", 2))
            {
                return Ok(Val::Num(n as f64));
            }
            // A decimal number, leading zeros allowed.
            let body = s.strip_prefix('-').unwrap_or(&s);
            let decimal = body.starts_with(|c: char| c.is_ascii_digit())
                && body
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
                && !body.ends_with('.');
            let n = s.parse::<f64>().ok().filter(|n| decimal && n.is_finite());
            Val::Num(n.ok_or_else(bad)?)
        }
        v => v,
    })
}

fn unary(args: &[Val], f: fn(f64) -> f64) -> Result<Val, Error> {
    match num(args, 0) {
        Some(n) => finite(f(n), "D3001"),
        None => Ok(Val::Undef),
    }
}

/// Rounds half to even at a decimal position, shifting in text to avoid binary error.
pub fn round_half_even(n: f64, precision: i32) -> f64 {
    let shift = |n: f64, by: i32| -> f64 {
        let s = format!("{n:e}");
        let (mantissa, exponent) = s.split_once('e').unwrap_or((&s, "0"));
        let exponent: i32 = exponent.parse().unwrap_or(0);
        format!("{mantissa}e{}", exponent.saturating_add(by))
            .parse()
            .unwrap_or(n)
    };
    if precision.abs() > 300 {
        return n;
    }
    shift(shift(n, precision).round_ties_even(), -precision)
}

fn round(_: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    Ok(match num(&args, 0) {
        Some(n) => {
            let precision = num(&args, 1).unwrap_or(0.0).clamp(-400.0, 400.0) as i32;
            Val::Num(round_half_even(n, precision) + 0.0)
        }
        None => Val::Undef,
    })
}

fn numbers(args: &[Val]) -> Option<Vec<f64>> {
    match first(args) {
        Val::Undef => None,
        v => Some(v.items().iter().filter_map(Val::as_num).collect()),
    }
}

fn aggregate(ev: &mut Evaluator, args: &[Val], f: fn(&[f64]) -> Option<f64>) -> Result<Val, Error> {
    let Some(n) = numbers(args) else {
        return Ok(Val::Undef);
    };
    ev.tick(n.len() as u64)?;
    match f(&n) {
        Some(n) => finite(n, "D1001"),
        None => Ok(Val::Undef),
    }
}

/// Merge sort with a comparator that can fail: `after(a, b)` says `a` belongs after `b`.
fn merge_sort(
    ev: &mut Evaluator,
    mut items: Vec<Val>,
    after: &mut dyn FnMut(&mut Evaluator, &Val, &Val) -> Result<bool, Error>,
) -> Result<Vec<Val>, Error> {
    let mut width = 1;
    let len = items.len();
    while width < len {
        let mut out = Vec::with_capacity(len);
        for chunk in items.chunks(width * 2) {
            let (left, right) = chunk.split_at(width.min(chunk.len()));
            let (mut i, mut j) = (0, 0);
            while i < left.len() && j < right.len() {
                ev.tick(1)?;
                if after(ev, &left[i], &right[j])? {
                    out.push(right[j].clone());
                    j += 1;
                } else {
                    out.push(left[i].clone());
                    i += 1;
                }
            }
            out.extend_from_slice(&left[i..]);
            out.extend_from_slice(&right[j..]);
        }
        items = out;
        width *= 2;
    }
    Ok(items)
}

fn sort(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let a = first(&args);
    if a.is_undef() {
        return Ok(Val::Undef);
    }
    if a.items().len() <= 1 {
        return Ok(a);
    }
    let items = a.items().to_vec();
    ev.charge(items.len() as u64)?;
    let sorted = match nth(&args, 1) {
        Val::Undef => {
            let numbers = items.iter().all(|v| matches!(v, Val::Num(_)));
            if !numbers && !items.iter().all(|v| matches!(v, Val::Str(_))) {
                return Err(Error::new(
                    "D3070",
                    "$sort without a function needs all numbers or all strings",
                ));
            }
            merge_sort(ev, items, &mut |_, a, b| {
                Ok(match (a, b) {
                    (Val::Num(a), Val::Num(b)) => a > b,
                    (Val::Str(a), Val::Str(b)) => a > b,
                    _ => false,
                })
            })?
        }
        f => merge_sort(ev, items, &mut |ev, a, b| {
            let r = ev.apply(&f, vec![a.clone(), b.clone()], &Val::Undef)?;
            Ok(boolean(&r))
        })?,
    };
    Val::array(sorted)
}

fn shuffle(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let a = first(&args);
    if a.is_undef() || a.items().len() <= 1 {
        return Ok(a);
    }
    let mut items = a.items().to_vec();
    ev.charge(items.len() as u64)?;
    for i in (1..items.len()).rev() {
        let j = (ev.next_random() % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
    Val::array(items)
}

/// Equal values hash to the same text, whatever the order of their keys.
fn canonical(v: &Val, out: &mut String) {
    match v {
        Val::Obj(o) => {
            let mut keys: Vec<&(Rc<str>, Val)> = o.entries.iter().collect();
            keys.sort_by(|a, b| a.0.cmp(&b.0));
            out.push('{');
            for (k, v) in keys {
                out.push_str(&serde_json::Value::String(k.to_string()).to_string());
                canonical(v, out);
                out.push(',');
            }
            out.push('}');
        }
        Val::Arr(a) => {
            out.push('[');
            for v in &a.items {
                canonical(v, out);
                out.push(',');
            }
            out.push(']');
        }
        Val::Str(s) => out.push_str(&serde_json::Value::String(s.to_string()).to_string()),
        Val::Num(n) => out.push_str(&(n + 0.0).to_string()),
        Val::Bool(b) => out.push_str(if *b { "t" } else { "f" }),
        Val::Null => out.push('n'),
        Val::Func(f) => out.push_str(&format!("F{:p}", Rc::as_ptr(f))),
        Val::Undef => out.push('u'),
    }
}

fn distinct(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let a = first(&args);
    let Val::Arr(arr) = &a else { return Ok(a) };
    if arr.items.len() <= 1 {
        return Ok(a);
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for v in &arr.items {
        ev.charge(v.size())?;
        let mut key = String::new();
        canonical(v, &mut key);
        if seen.insert(key) {
            out.push(v.clone());
        }
    }
    Arr::build(out, arr.seq, false, false)
}

fn zip(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let len = args.iter().map(|a| a.items().len()).min().unwrap_or(0);
    ev.charge((len * args.len()) as u64)?;
    let rows = (0..len)
        .map(|i| Val::array(args.iter().map(|a| a.items()[i].clone()).collect()))
        .collect::<Result<_, _>>()?;
    Val::array(rows)
}

fn keys_of(ev: &mut Evaluator, v: &Val, out: &mut Vec<Val>) -> Result<(), Error> {
    let mut seen = std::collections::HashSet::new();
    let mut open = vec![v];
    while let Some(v) = open.pop() {
        ev.tick(1)?;
        match v {
            Val::Obj(o) => {
                for (k, _) in &o.entries {
                    ev.tick(1)?;
                    if seen.insert(k.clone()) {
                        out.push(Val::Str(k.clone()));
                    }
                }
            }
            Val::Arr(a) => open.extend(a.items.iter().rev()),
            _ => {}
        }
    }
    Ok(())
}

fn keys(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let mut out = Vec::new();
    keys_of(ev, &first(&args), &mut out)?;
    Val::seq(out)
}

fn lookup_key(ev: &mut Evaluator, v: &Val, key: &str) -> Result<Val, Error> {
    ev.tick(1)?;
    Ok(match v {
        Val::Obj(o) => o.get(key).cloned().unwrap_or_default(),
        Val::Arr(a) => {
            let mut out = Vec::new();
            for v in &a.items {
                out.extend_from_slice(lookup_key(ev, v, key)?.items());
            }
            ev.charge(out.len() as u64)?;
            Val::seq(out)?
        }
        _ => Val::Undef,
    })
}

fn lookup(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let key = text(&args, 1).unwrap_or_else(|| Rc::from(""));
    lookup_key(ev, &first(&args), &key)
}

fn spread_value(ev: &mut Evaluator, v: Val) -> Result<Val, Error> {
    Ok(match v {
        Val::Arr(a) => {
            let mut out = Val::seq(Vec::new())?;
            for v in &a.items {
                let s = spread_value(ev, v.clone())?;
                ev.charge(s.items().len() as u64)?;
                out = append(out, s)?;
            }
            out
        }
        Val::Obj(o) => {
            ev.charge(o.entries.len() as u64)?;
            Val::seq(
                o.entries
                    .iter()
                    .map(|e| Val::object(vec![e.clone()]))
                    .collect::<Result<_, _>>()?,
            )?
        }
        v => v,
    })
}

fn spread(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    spread_value(ev, first(&args))
}

fn merge(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let a = first(&args);
    if a.is_undef() {
        return Ok(Val::Undef);
    }
    let mut entries: Vec<(Rc<str>, Val)> = Vec::new();
    let mut at: HashMap<Rc<str>, usize> = HashMap::new();
    for v in a.items() {
        let Val::Obj(o) = v else { continue };
        for (k, v) in &o.entries {
            ev.charge(1)?;
            match at.get(k) {
                Some(&i) => entries[i].1 = v.clone(),
                None => {
                    at.insert(k.clone(), entries.len());
                    entries.push((k.clone(), v.clone()));
                }
            }
        }
    }
    Val::object(entries)
}

fn arity(f: &Val) -> usize {
    match f {
        Val::Func(f) => f.arity(),
        _ => 0,
    }
}

/// The arguments a higher-order function passes: as many as `f` declares, at least one.
fn hof_args(f: &Val, value: &Val, index: Val, all: &Val) -> Vec<Val> {
    let mut args = vec![value.clone()];
    let n = arity(f);
    if n >= 2 {
        args.push(index);
    }
    if n >= 3 {
        args.push(all.clone());
    }
    args
}

/// Calls `f` for each item of `a` and hands every result to `each`.
fn over(
    ev: &mut Evaluator,
    a: &Val,
    f: &Val,
    mut each: impl FnMut(&Val, Val) -> Result<bool, Error>,
) -> Result<(), Error> {
    let all = match a {
        Val::Arr(_) => a.clone(),
        v => Val::array(vec![v.clone()])?,
    };
    for (i, item) in all.items().iter().enumerate() {
        let args = hof_args(f, item, Val::Num(i as f64), &all);
        let r = ev.apply(f, args, &Val::Undef)?;
        ev.charge(r.items().len() as u64 + 1)?;
        if !each(item, r)? {
            break;
        }
    }
    Ok(())
}

fn map(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let a = first(&args);
    if a.is_undef() {
        return Ok(Val::Undef);
    }
    let mut out = Vec::new();
    over(ev, &a, &nth(&args, 1), |_, r| {
        if !r.is_undef() {
            out.push(r);
        }
        Ok(true)
    })?;
    Val::seq(out)
}

fn filter(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let a = first(&args);
    if a.is_undef() {
        return Ok(Val::Undef);
    }
    let mut out = Vec::new();
    over(ev, &a, &nth(&args, 1), |item, r| {
        if boolean(&r) {
            out.push(item.clone());
        }
        Ok(true)
    })?;
    Val::seq(out)
}

fn single(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let a = first(&args);
    if a.is_undef() {
        return Ok(Val::Undef);
    }
    let f = nth(&args, 1);
    let mut found = None;
    let mut keep = |item: &Val, matched: bool| {
        if matched && found.replace(item.clone()).is_some() {
            return Err(Error::new("D3138", "$single matched more than one value"));
        }
        Ok(true)
    };
    if f.is_undef() {
        for item in a.items() {
            keep(item, true)?;
        }
    } else {
        over(ev, &a, &f, |item, r| keep(item, boolean(&r)))?;
    }
    found.ok_or_else(|| Error::new("D3139", "$single matched no value"))
}

fn reduce(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let a = first(&args);
    if a.is_undef() {
        return Ok(Val::Undef);
    }
    let f = nth(&args, 1);
    let n = arity(&f);
    if n < 2 {
        return Err(Error::new(
            "D3050",
            "the function of $reduce needs two arguments",
        ));
    }
    let init = nth(&args, 2);
    let items = a.items();
    let (mut acc, start) = match init {
        Val::Undef if !items.is_empty() => (items[0].clone(), 1),
        v => (v, 0),
    };
    for (i, item) in items.iter().enumerate().skip(start) {
        let mut call = vec![acc, item.clone()];
        if n >= 3 {
            call.push(Val::Num(i as f64));
        }
        if n >= 4 {
            call.push(a.clone());
        }
        acc = ev.apply(&f, call, &Val::Undef)?;
    }
    Ok(acc)
}

/// Calls `f(value, key, object)` for each field.
fn over_fields(
    ev: &mut Evaluator,
    object: &Val,
    f: &Val,
    mut each: impl FnMut(&(Rc<str>, Val), Val),
) -> Result<(), Error> {
    let Val::Obj(o) = object else { return Ok(()) };
    for e in &o.entries {
        let args = hof_args(f, &e.1, Val::Str(e.0.clone()), object);
        let r = ev.apply(f, args, &Val::Undef)?;
        ev.charge(r.items().len() as u64 + 1)?;
        each(e, r);
    }
    Ok(())
}

fn sift(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let o = first(&args);
    let f = nth(&args, 1);
    let mut out = Vec::new();
    over_fields(ev, &o, &f, |e, r| {
        if boolean(&r) {
            out.push(e.clone());
        }
    })?;
    if out.is_empty() {
        Ok(Val::Undef)
    } else {
        Val::object(out)
    }
}

fn each(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let o = first(&args);
    if o.is_undef() {
        return Ok(Val::Undef);
    }
    let mut out = Vec::new();
    over_fields(ev, &o, &nth(&args, 1), |_, r| {
        if !r.is_undef() {
            out.push(r);
        }
    })?;
    Val::seq(out)
}

macro_rules! builtins {
    ($($name:literal $signature:literal $arity:literal $run:expr;)*) => {
        &[$(Builtin { name: $name, signature: $signature, arity: $arity, run: $run }),*]
    };
}

static LIBRARY: &[Builtin] = builtins![
    "string" "<x-b?:s>" 1 |ev, a, _| match stringify(&first(&a), nth(&a, 1).as_num().is_none() && boolean(&nth(&a, 1)))? {
        Some(s) => string(ev, s),
        None => Ok(Val::Undef),
    };
    "length" "<s-:n>" 1 |_, a, _| Ok(text(&a, 0).map_or(Val::Undef, |s| Val::Num(s.chars().count() as f64)));
    "substring" "<s-nn?:s>" 3 substring;
    "substringBefore" "<s-s:s>" 2 |ev, a, _| {
        let cut = text(&a, 1).unwrap_or_else(|| Rc::from(""));
        on_text(ev, &a, |s| s.find(&*cut).map_or(s, |i| &s[..i]).to_string())
    };
    "substringAfter" "<s-s:s>" 2 |ev, a, _| {
        let cut = text(&a, 1).unwrap_or_else(|| Rc::from(""));
        on_text(ev, &a, |s| s.find(&*cut).map_or(s, |i| &s[i + cut.len()..]).to_string())
    };
    "uppercase" "<s-:s>" 1 |ev, a, _| on_text(ev, &a, str::to_uppercase);
    "lowercase" "<s-:s>" 1 |ev, a, _| on_text(ev, &a, str::to_lowercase);
    "trim" "<s-:s>" 1 |ev, a, _| on_text(ev, &a, |s| {
        s.split([' ', '\t', '\n', '\r']).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
    });
    "pad" "<s-ns?:s>" 3 pad;
    "contains" "<s-(sf):b>" 2 contains;
    "split" "<s-(sf)n?:a<s>>" 3 split;
    "join" "<a<s>s?:s>" 2 join;
    "match" "<s-f<s:o>n?:a<o>>" 3 matches;
    "replace" "<s-(sf)(sf)n?:s>" 4 replace;
    "base64encode" "<s-:s>" 1 |ev, a, _| on_text(ev, &a, |s| base64::engine::general_purpose::STANDARD.encode(s));
    "base64decode" "<s-:s>" 1 |ev, a, _| url(ev, &a, |s| {
        base64::engine::general_purpose::STANDARD
            .decode(s)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .ok_or_else(|| Error::new("D3137", "not a base64 encoding of text"))
    });
    "encodeUrlComponent" "<s-:s>" 1 |ev, a, _| url(ev, &a, |s| Ok(percent_encode(s, UNRESERVED)));
    "encodeUrl" "<s-:s>" 1 |ev, a, _| url(ev, &a, |s| {
        Ok(percent_encode(s, &format!("{UNRESERVED}{URI_RESERVED}")))
    });
    "decodeUrlComponent" "<s-:s>" 1 |ev, a, _| url(ev, &a, |s| percent_decode(s, ""));
    "decodeUrl" "<s-:s>" 1 |ev, a, _| url(ev, &a, |s| percent_decode(s, URI_RESERVED));

    "number" "<(nsb)-:n>" 1 number;
    "abs" "<n-:n>" 1 |_, a, _| unary(&a, f64::abs);
    "floor" "<n-:n>" 1 |_, a, _| unary(&a, f64::floor);
    "ceil" "<n-:n>" 1 |_, a, _| unary(&a, f64::ceil);
    "round" "<n-n?:n>" 2 round;
    "sqrt" "<n-:n>" 1 |_, a, _| match num(&a, 0) {
        Some(n) if n < 0.0 => Err(Error::new("D3060", "$sqrt of a negative number")),
        _ => unary(&a, f64::sqrt),
    };
    "power" "<n-n:n>" 2 |_, a, _| match (num(&a, 0), num(&a, 1)) {
        (Some(x), Some(y)) => finite(x.powf(y), "D3061"),
        _ => Ok(Val::Undef),
    };
    "random" "<:n>" 0 |ev, _, _| Ok(Val::Num((ev.next_random() >> 11) as f64 / (1u64 << 53) as f64));
    "sum" "<a<n>:n>" 1 |ev, a, _| aggregate(ev, &a, |n| Some(n.iter().sum()));
    "max" "<a<n>:n>" 1 |ev, a, _| aggregate(ev, &a, |n| n.iter().copied().reduce(f64::max));
    "min" "<a<n>:n>" 1 |ev, a, _| aggregate(ev, &a, |n| n.iter().copied().reduce(f64::min));
    "average" "<a<n>:n>" 1 |ev, a, _| aggregate(ev, &a, |n| {
        (!n.is_empty()).then(|| n.iter().sum::<f64>() / n.len() as f64)
    });

    "boolean" "<x-:b>" 1 |_, a, _| Ok(match first(&a) {
        Val::Undef => Val::Undef,
        v => Val::Bool(boolean(&v)),
    });
    "not" "<x-:b>" 1 |_, a, _| Ok(match first(&a) {
        Val::Undef => Val::Undef,
        v => Val::Bool(!boolean(&v)),
    });
    "exists" "<x:b>" 1 |_, a, _| Ok(Val::Bool(!first(&a).is_undef()));

    "count" "<a:n>" 1 |_, a, _| Ok(Val::Num(first(&a).items().len() as f64));
    "append" "<xx:a>" 2 |ev, a, _| {
        let (x, y) = (first(&a), nth(&a, 1));
        ev.charge((x.items().len() + y.items().len()) as u64)?;
        append(x, y)
    };
    "sort" "<af?:a>" 2 sort;
    "reverse" "<a:a>" 1 |ev, a, _| match first(&a) {
        Val::Arr(x) => {
            ev.charge(x.items.len() as u64)?;
            Val::array(x.items.iter().rev().cloned().collect())
        }
        v => Ok(v),
    };
    "shuffle" "<a:a>" 1 shuffle;
    "distinct" "<x:x>" 1 distinct;
    "zip" "<a+>" 1 zip;

    "keys" "<x-:a<s>>" 1 keys;
    "lookup" "<x-s:x>" 2 lookup;
    "spread" "<x-:a<o>>" 1 spread;
    "merge" "<a<o>:o>" 1 merge;
    "sift" "<o-f?:o>" 2 sift;
    "each" "<o-f:a>" 2 each;
    "error" "<s?:x>" 1 |_, a, _| Err(Error::new(
        "D3137",
        text(&a, 0).map_or_else(|| "$error() was called".to_string(), |s| s.to_string()),
    ));
    "assert" "<bs?:x>" 2 |_, a, _| match first(&a) {
        Val::Bool(false) => Err(Error::new(
            "D3141",
            text(&a, 1).map_or_else(|| "$assert() failed".to_string(), |s| s.to_string()),
        )),
        _ => Ok(Val::Undef),
    };
    "type" "<x:s>" 1 |_, a, _| Ok(match first(&a) {
        Val::Undef => Val::Undef,
        Val::Null => Val::str("null"),
        Val::Bool(_) => Val::str("boolean"),
        Val::Num(_) => Val::str("number"),
        Val::Str(_) => Val::str("string"),
        Val::Arr(_) => Val::str("array"),
        Val::Obj(_) => Val::str("object"),
        Val::Func(_) => Val::str("function"),
    });
    "clone" "<(oa)-:o>" 1 |_, a, _| Ok(first(&a));

    "map" "<af>" 2 map;
    "filter" "<af>" 2 filter;
    "single" "<af?>" 2 single;
    "reduce" "<afj?:j>" 3 reduce;

    "now" "<s?s?:s>" 2 |ev, a, _| {
        let s = datetime::format(ev.now_ms, text(&a, 0).as_deref(), text(&a, 1).as_deref())?;
        string(ev, s)
    };
    "millis" "<:n>" 0 |ev, _, _| Ok(Val::Num(ev.now_ms as f64));
    "fromMillis" "<n-s?s?:s>" 3 |ev, a, _| match num(&a, 0) {
        Some(ms) => {
            let s = datetime::format(ms as i64, text(&a, 1).as_deref(), text(&a, 2).as_deref())?;
            string(ev, s)
        }
        None => Ok(Val::Undef),
    };
    "toMillis" "<s-s?:n>" 2 |ev, a, _| match text(&a, 0) {
        Some(s) => Ok(datetime::parse(&s, text(&a, 1).as_deref(), ev.now_ms)?
            .map_or(Val::Undef, |ms| Val::Num(ms as f64))),
        None => Ok(Val::Undef),
    };

    "formatNumber" "<n-so?:s>" 3 |ev, a, _| match num(&a, 0) {
        Some(n) => {
            let s = numfmt::decimal(n, &text(&a, 1).unwrap_or_else(|| Rc::from("")), &nth(&a, 2))?;
            string(ev, s)
        }
        None => Ok(Val::Undef),
    };
    "formatBase" "<n-n?:s>" 2 |ev, a, _| match num(&a, 0) {
        Some(n) => {
            let s = numfmt::base(n, num(&a, 1).unwrap_or(10.0))?;
            string(ev, s)
        }
        None => Ok(Val::Undef),
    };
    "formatInteger" "<n-s:s>" 2 |ev, a, _| match num(&a, 0) {
        Some(n) => {
            let s = numfmt::integer(n, &text(&a, 1).unwrap_or_else(|| Rc::from("")))?;
            string(ev, s)
        }
        None => Ok(Val::Undef),
    };
    "parseInteger" "<s-s:n>" 2 |_, a, _| match text(&a, 0) {
        Some(s) => Ok(numfmt::parse_integer(&s, &text(&a, 1).unwrap_or_else(|| Rc::from("")))?
            .map_or(Val::Undef, Val::Num)),
        None => Ok(Val::Undef),
    };
];

fn find(name: &str, extensions: &Extensions) -> Option<&'static Builtin> {
    extensions.0.iter().chain(LIBRARY).find(|b| b.name == name)
}

pub fn exists(name: &str) -> bool {
    find(name, &Extensions::default()).is_some()
}

/// The library function called `name`, or undefined.
pub fn builtin(name: &str, extensions: &Extensions) -> Result<Val, Error> {
    Ok(match find(name, extensions) {
        Some(b) => Val::Func(Rc::new(Function::Builtin(
            b,
            Signature::parse(b.signature)?,
        ))),
        None => Val::Undef,
    })
}
