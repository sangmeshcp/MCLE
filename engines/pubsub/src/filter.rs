//! Filter policies in the SNS and EventBridge pattern language, applied to a JSON document:
//! a message's attributes (`{"name": value}`) or its parsed body.
//!
//! A policy maps each key to a list of rules (or, for nested documents, to a nested policy);
//! every key must match, and a key matches when any rule matches its value, or any element
//! when the value is an array. `$or` takes a list of policies, any of which may match.

use serde_json::Value;

/// Why a policy was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid(pub String);

/// Checks that `policy` uses only supported rules.
pub fn validate(policy: &Value) -> Result<(), Invalid> {
    let Some(obj) = policy.as_object() else {
        return Err(Invalid("Filter policy must be a JSON object".into()));
    };
    for (k, v) in obj {
        if k == "$or" {
            let Some(alts) = v.as_array().filter(|a| a.len() >= 2) else {
                return Err(Invalid("$or must list at least two policies".into()));
            };
            for a in alts {
                validate(a)?;
            }
            continue;
        }
        match v {
            Value::Object(_) => validate(v)?,
            Value::Array(rules) => {
                for r in rules {
                    rule_ok(r)?;
                }
            }
            _ => return Err(Invalid(format!("Match value for {k} must be an array"))),
        }
    }
    Ok(())
}

fn rule_ok(r: &Value) -> Result<(), Invalid> {
    let Value::Object(o) = r else {
        return Ok(());
    };
    let Some((op, arg)) = o.iter().next().filter(|_| o.len() == 1) else {
        return Err(Invalid(
            "A rule object must have exactly one operator".into(),
        ));
    };
    let ok = match op.as_str() {
        "prefix" | "suffix" | "equals-ignore-case" => {
            arg.is_string() || arg.get("equals-ignore-case").is_some_and(Value::is_string)
        }
        "exists" => arg.is_boolean(),
        "anything-but" => true,
        "numeric" => numeric_ok(arg),
        "cidr" => arg.is_string(),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(Invalid(format!("Unrecognized match type {op}")))
    }
}

fn numeric_ok(arg: &Value) -> bool {
    let Some(a) = arg.as_array() else {
        return false;
    };
    a.len() % 2 == 0
        && !a.is_empty()
        && a.chunks(2).all(|c| {
            matches!(c[0].as_str(), Some("<" | "<=" | "=" | ">" | ">=")) && c[1].is_number()
        })
}

/// Whether `doc` satisfies `policy`.
pub fn matches(policy: &Value, doc: &Value) -> bool {
    let Some(obj) = policy.as_object() else {
        return false;
    };
    obj.iter().all(|(k, rules)| {
        if k == "$or" {
            return rules
                .as_array()
                .is_some_and(|alts| alts.iter().any(|p| matches(p, doc)));
        }
        let value = doc.get(k);
        match rules {
            Value::Object(_) => value.is_some_and(|v| {
                // A nested policy against an array of objects matches any element.
                match v {
                    Value::Array(items) => items.iter().any(|i| matches(rules, i)),
                    _ => matches(rules, v),
                }
            }),
            Value::Array(list) => list.iter().any(|r| rule(r, value)),
            _ => false,
        }
    })
}

fn rule(r: &Value, value: Option<&Value>) -> bool {
    if let Some(exists) = r.get("exists").and_then(Value::as_bool) {
        return value.is_some_and(|v| !v.is_null()) == exists;
    }
    let Some(value) = value else {
        return false;
    };
    match value {
        Value::Array(items) => items.iter().any(|v| scalar(r, v)),
        v => scalar(r, v),
    }
}

fn as_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

fn scalar(r: &Value, v: &Value) -> bool {
    match r {
        Value::String(s) => v.as_str() == Some(s),
        Value::Number(n) => as_number(v).zip(n.as_f64()).is_some_and(|(a, b)| a == b),
        Value::Bool(b) => v.as_bool() == Some(*b),
        Value::Null => v.is_null(),
        Value::Object(o) => {
            let Some((op, arg)) = o.iter().next() else {
                return false;
            };
            let text = v.as_str();
            match op.as_str() {
                "prefix" => match arg {
                    Value::String(p) => text.is_some_and(|t| t.starts_with(p.as_str())),
                    _ => arg["equals-ignore-case"].as_str().is_some_and(|p| {
                        text.is_some_and(|t| t.to_lowercase().starts_with(&p.to_lowercase()))
                    }),
                },
                "suffix" => match arg {
                    Value::String(p) => text.is_some_and(|t| t.ends_with(p.as_str())),
                    _ => arg["equals-ignore-case"].as_str().is_some_and(|p| {
                        text.is_some_and(|t| t.to_lowercase().ends_with(&p.to_lowercase()))
                    }),
                },
                "equals-ignore-case" => arg
                    .as_str()
                    .zip(text)
                    .is_some_and(|(a, t)| a.eq_ignore_ascii_case(t)),
                "anything-but" => match arg {
                    Value::Array(list) => !list.iter().any(|x| scalar(x, v)),
                    Value::Object(_) => !scalar(arg, v),
                    x => !scalar(x, v),
                },
                "numeric" => {
                    let Some(n) = as_number(v) else {
                        return false;
                    };
                    arg.as_array().is_some_and(|a| {
                        a.chunks(2).all(|c| {
                            let Some(b) = as_number(&c[1]) else {
                                return false;
                            };
                            match c[0].as_str() {
                                Some("<") => n < b,
                                Some("<=") => n <= b,
                                Some("=") => n == b,
                                Some(">") => n > b,
                                Some(">=") => n >= b,
                                _ => false,
                            }
                        })
                    })
                }
                "cidr" => arg.as_str().zip(text).is_some_and(|(c, ip)| in_cidr(c, ip)),
                _ => false,
            }
        }
        Value::Array(_) => false,
    }
}

fn ipv4(s: &str) -> Option<u32> {
    let parts: Vec<u8> = s
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    (parts.len() == 4).then(|| u32::from_be_bytes([parts[0], parts[1], parts[2], parts[3]]))
}

fn in_cidr(cidr: &str, ip: &str) -> bool {
    let (net, bits) = cidr.split_once('/').unwrap_or((cidr, "32"));
    let (Some(net), Some(ip), Ok(bits)) = (ipv4(net), ipv4(ip), bits.parse::<u32>()) else {
        return false;
    };
    let mask = if bits == 0 {
        0
    } else {
        u32::MAX << (32 - bits.min(32))
    };
    net & mask == ip & mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_values_and_any_of() {
        let p = json!({"store": ["example_corp", "other"], "price": [100]});
        assert!(matches(&p, &json!({"store": "other", "price": 100})));
        assert!(!matches(&p, &json!({"store": "other", "price": 101})));
        assert!(!matches(&p, &json!({"store": "other"})));
        assert!(matches(
            &json!({"tags": ["b"]}),
            &json!({"tags": ["a", "b"]})
        ));
    }

    #[test]
    fn operators() {
        let doc = json!({"name": "Order-42", "price": 12.5, "ip": "10.0.3.4"});
        for (p, want) in [
            (json!({"name": [{"prefix": "Order"}]}), true),
            (json!({"name": [{"suffix": "42"}]}), true),
            (json!({"name": [{"equals-ignore-case": "order-42"}]}), true),
            (
                json!({"name": [{"prefix": {"equals-ignore-case": "ORDER"}}]}),
                true,
            ),
            (json!({"name": [{"anything-but": ["Order-42"]}]}), false),
            (json!({"name": [{"anything-but": {"prefix": "Inv"}}]}), true),
            (json!({"price": [{"numeric": [">", 10, "<=", 12.5]}]}), true),
            (json!({"price": [{"numeric": ["<", 10]}]}), false),
            (json!({"missing": [{"exists": false}]}), true),
            (json!({"name": [{"exists": true}]}), true),
            (json!({"ip": [{"cidr": "10.0.0.0/16"}]}), true),
            (json!({"$or": [{"name": ["x"]}, {"price": [12.5]}]}), true),
        ] {
            assert_eq!(matches(&p, &doc), want, "{p}");
            assert_eq!(validate(&p), Ok(()), "{p}");
        }
    }

    #[test]
    fn nested_body_policies() {
        let p = json!({"order": {"status": ["paid"], "items": {"sku": [{"prefix": "A"}]}}});
        let doc = json!({"order": {"status": "paid", "items": [{"sku": "B1"}, {"sku": "A7"}]}});
        assert!(matches(&p, &doc));
        assert!(!matches(&p, &json!({"order": {"status": "new"}})));
    }

    #[test]
    fn rejects_unknown_rules() {
        assert!(validate(&json!({"a": [{"wildcard-ish": "x"}]})).is_err());
        assert!(validate(&json!({"a": "x"})).is_err());
        assert!(validate(&json!(["x"])).is_err());
    }
}
