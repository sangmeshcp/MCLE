//! Attribute values in their JSON form: typing, comparison, sets and decimal arithmetic.

use base64::Engine as _;
use mcle_engine_kvdoc::{cmp_decimal, Key};
use serde_json::{json, Value};
use std::cmp::Ordering;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

pub fn type_of(v: &Value) -> &str {
    v.as_object()
        .and_then(|o| o.keys().next())
        .map(String::as_str)
        .unwrap_or("")
}

pub enum Scalar {
    S(String),
    N(String),
    B(Vec<u8>),
}

pub fn scalar(v: &Value) -> Option<Scalar> {
    let o = v.as_object()?;
    if let Some(s) = o.get("S").and_then(Value::as_str) {
        return Some(Scalar::S(s.into()));
    }
    if let Some(n) = o.get("N").and_then(Value::as_str) {
        return Some(Scalar::N(n.into()));
    }
    let b = o.get("B").and_then(Value::as_str)?;
    Some(Scalar::B(B64.decode(b).ok()?))
}

pub fn to_key(v: &Value) -> Option<Key> {
    Some(match scalar(v)? {
        Scalar::S(s) => Key::S(s),
        Scalar::N(n) => Key::N(n),
        Scalar::B(b) => Key::B(b),
    })
}

/// Ordering of two scalars of the same type; `None` for other types.
pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (scalar(a)?, scalar(b)?) {
        (Scalar::S(x), Scalar::S(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
        (Scalar::N(x), Scalar::N(y)) => Some(cmp_decimal(&x, &y)),
        (Scalar::B(x), Scalar::B(y)) => Some(x.cmp(&y)),
        _ => None,
    }
}

fn members(v: &Value) -> Vec<Value> {
    let t = type_of(v);
    let inner = &t[..1];
    v[t].as_array()
        .map(|a| a.iter().map(|m| json!({inner: m})).collect())
        .unwrap_or_default()
}

pub fn equal(a: &Value, b: &Value) -> bool {
    let (ta, tb) = (type_of(a), type_of(b));
    if ta != tb {
        return false;
    }
    match ta {
        "S" | "N" | "B" => compare(a, b) == Some(Ordering::Equal),
        "SS" | "NS" | "BS" => {
            let (x, y) = (members(a), members(b));
            x.len() == y.len() && x.iter().all(|m| y.iter().any(|n| equal(m, n)))
        }
        "L" => {
            let (x, y) = (a["L"].as_array(), b["L"].as_array());
            match (x, y) {
                (Some(x), Some(y)) => {
                    x.len() == y.len() && x.iter().zip(y).all(|(p, q)| equal(p, q))
                }
                _ => false,
            }
        }
        "M" => {
            let (x, y) = (a["M"].as_object(), b["M"].as_object());
            match (x, y) {
                (Some(x), Some(y)) => {
                    x.len() == y.len()
                        && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| equal(v, w)))
                }
                _ => false,
            }
        }
        _ => a == b,
    }
}

pub fn contains(haystack: &Value, needle: &Value) -> bool {
    match type_of(haystack) {
        "S" => match (scalar(haystack), scalar(needle)) {
            (Some(Scalar::S(h)), Some(Scalar::S(n))) => h.contains(&n),
            _ => false,
        },
        "B" => match (scalar(haystack), scalar(needle)) {
            (Some(Scalar::B(h)), Some(Scalar::B(n))) => {
                n.is_empty() || h.windows(n.len()).any(|w| w == n.as_slice())
            }
            _ => false,
        },
        "SS" | "NS" | "BS" => members(haystack).iter().any(|m| equal(m, needle)),
        "L" => haystack["L"]
            .as_array()
            .is_some_and(|l| l.iter().any(|m| equal(m, needle))),
        _ => false,
    }
}

pub fn size_of(v: &Value) -> Option<usize> {
    Some(match type_of(v) {
        "S" => v["S"].as_str()?.len(),
        "B" => B64.decode(v["B"].as_str()?).ok()?.len(),
        "SS" | "NS" | "BS" | "L" => v[type_of(v)].as_array()?.len(),
        "M" => v["M"].as_object()?.len(),
        _ => return None,
    })
}

pub fn set_union(a: &Value, b: &Value) -> Value {
    let t = type_of(a).to_string();
    let mut out: Vec<Value> = a[&t].as_array().cloned().unwrap_or_default();
    for m in members(b) {
        if !members(a).iter().any(|x| equal(x, &m)) {
            out.push(m[&t[..1]].clone());
        }
    }
    json!({t: out})
}

/// `a` without the members of `b`, or `None` when nothing is left.
pub fn set_minus(a: &Value, b: &Value) -> Option<Value> {
    let t = type_of(a).to_string();
    let drop = members(b);
    let left: Vec<Value> = members(a)
        .into_iter()
        .filter(|m| !drop.iter().any(|d| equal(d, m)))
        .map(|m| m[&t[..1]].clone())
        .collect();
    (!left.is_empty()).then(|| json!({t: left}))
}

/// `(negative, digits, scale)` of a decimal; the value is `digits * 10^-scale`.
fn parse_decimal(s: &str) -> Result<(bool, i128, u32), String> {
    let bad = || format!("A value provided cannot be converted into a number: {s}");
    let t = s.trim();
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let (mantissa, exp) = match t.find(['e', 'E']) {
        Some(i) => (&t[..i], t[i + 1..].parse::<i32>().map_err(|_| bad())?),
        None => (t, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int.is_empty() && frac.is_empty()
        || !int.chars().chain(frac.chars()).all(|c| c.is_ascii_digit())
    {
        return Err(bad());
    }
    let mut digits: i128 = format!("{int}{frac}").parse().map_err(|_| bad())?;
    let mut scale = frac.len() as i32 - exp;
    while scale < 0 {
        digits = digits.checked_mul(10).ok_or_else(bad)?;
        scale += 1;
    }
    Ok((neg, digits, scale as u32))
}

fn format_decimal(neg: bool, digits: i128, scale: u32) -> String {
    let s = digits.unsigned_abs().to_string();
    let s = if scale == 0 {
        s
    } else {
        let width = scale as usize + 1;
        let s = format!("{s:0>width$}");
        let (i, f) = s.split_at(s.len() - scale as usize);
        let f = f.trim_end_matches('0');
        if f.is_empty() {
            i.to_string()
        } else {
            format!("{i}.{f}")
        }
    };
    if neg && digits != 0 && s != "0" {
        format!("-{s}")
    } else {
        s
    }
}

/// Validates and normalizes a number as DynamoDB stores it.
pub fn normalize_number(s: &str) -> Result<String, String> {
    let (neg, d, scale) = parse_decimal(s)?;
    if d.unsigned_abs().to_string().trim_end_matches('0').len() > 38 {
        return Err("Attempting to store more than 38 significant digits in a Number".into());
    }
    Ok(format_decimal(neg, d, scale))
}

pub fn add_numbers(a: &str, b: &str) -> Result<String, String> {
    let (an, ad, asc) = parse_decimal(a)?;
    let (bn, bd, bsc) = parse_decimal(b)?;
    let scale = asc.max(bsc);
    let overflow = || {
        "Number overflow. Attempting to store a number with magnitude larger than supported range"
            .to_string()
    };
    let up = |d: i128, s: u32| d.checked_mul(10i128.checked_pow(scale - s)?);
    let x = up(ad, asc).ok_or_else(overflow)? * if an { -1 } else { 1 };
    let y = up(bd, bsc).ok_or_else(overflow)? * if bn { -1 } else { 1 };
    let sum = x.checked_add(y).ok_or_else(overflow)?;
    Ok(format_decimal(sum < 0, sum, scale))
}

/// Checks an item's attribute values the way DynamoDB validates input.
pub fn validate(v: &Value) -> Result<(), String> {
    validate_at(v, 1)
}

/// The documented limit on lists and maps inside one another.
const MAX_LEVELS: usize = 32;

fn validate_at(v: &Value, level: usize) -> Result<(), String> {
    if level > MAX_LEVELS {
        return Err("Nesting Levels have exceeded supported limits".into());
    }
    let o = v
        .as_object()
        .filter(|o| o.len() == 1)
        .ok_or("Supplied AttributeValue has more than one datatypes set, must contain exactly one of the supported datatypes")?;
    let (t, inner) = o.iter().next().ok_or("Supplied AttributeValue is empty")?;
    match t.as_str() {
        "S" => {
            inner.as_str().ok_or("Invalid S")?;
        }
        "N" => {
            normalize_number(inner.as_str().ok_or("Invalid N")?)?;
        }
        "B" => {
            B64.decode(inner.as_str().ok_or("Invalid B")?)
                .map_err(|_| "Invalid B")?;
        }
        "BOOL" => {
            inner.as_bool().ok_or("Invalid BOOL")?;
        }
        "NULL" => {}
        "SS" | "NS" | "BS" => {
            let a = inner.as_array().ok_or("Invalid set")?;
            if a.is_empty() {
                return Err(
                    "One or more parameter values were invalid: An string set  may not be empty"
                        .into(),
                );
            }
            let ms = members(v);
            for (i, m) in ms.iter().enumerate() {
                validate_at(m, level)?;
                if ms[..i].iter().any(|x| equal(x, m)) {
                    return Err(format!("One or more parameter values were invalid: Input collection {inner} contains duplicates."));
                }
            }
        }
        "L" => {
            for m in inner.as_array().ok_or("Invalid L")? {
                validate_at(m, level + 1)?;
            }
        }
        "M" => {
            for m in inner.as_object().ok_or("Invalid M")?.values() {
                validate_at(m, level + 1)?;
            }
        }
        t => {
            return Err(format!(
                "Supplied AttributeValue has an unsupported datatype: {t}"
            ))
        }
    }
    Ok(())
}

/// Item size as DynamoDB counts it: attribute names plus values.
pub fn item_size(item: &serde_json::Map<String, Value>) -> usize {
    fn value(v: &Value) -> usize {
        match type_of(v) {
            "S" | "B" | "N" => size_of(v)
                .or_else(|| v["N"].as_str().map(str::len))
                .unwrap_or(0),
            "BOOL" | "NULL" => 1,
            "SS" | "NS" | "BS" => members(v).iter().map(value).sum(),
            "L" => {
                3 + v["L"]
                    .as_array()
                    .map(|l| l.iter().map(|x| 1 + value(x)).sum())
                    .unwrap_or(0)
            }
            "M" => {
                3 + v["M"]
                    .as_object()
                    .map(|m| m.iter().map(|(k, x)| 1 + k.len() + value(x)).sum())
                    .unwrap_or(0)
            }
            _ => 0,
        }
    }
    item.iter().map(|(k, v)| k.len() + value(v)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_arithmetic() {
        assert_eq!(add_numbers("1.5", "2.25").unwrap(), "3.75");
        assert_eq!(add_numbers("10", "-10").unwrap(), "0");
        assert_eq!(add_numbers("-1", "0.5").unwrap(), "-0.5");
        assert_eq!(add_numbers("1e2", "1").unwrap(), "101");
        assert_eq!(normalize_number("007.500").unwrap(), "7.5");
    }
}
