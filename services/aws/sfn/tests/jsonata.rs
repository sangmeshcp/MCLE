//! Cases from the JSONata test suite (see `tests/data/README.md`). `JSONATA_SUITE` points at a
//! full checkout of `test/test-suite` to run every case and print the pass rate.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_svc_aws_sfn::jsonata::{evaluate, Limits, Request};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

fn read(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Every case of a suite directory as one self-contained object each.
fn suite(dir: &Path) -> (BTreeMap<String, Value>, Map<String, Value>) {
    let mut datasets = Map::new();
    for f in std::fs::read_dir(dir.join("datasets")).unwrap() {
        let p = f.unwrap().path();
        let name = p.file_stem().unwrap().to_string_lossy().into_owned();
        datasets.insert(name, read(&p));
    }
    let mut cases = BTreeMap::new();
    for group in std::fs::read_dir(dir.join("groups")).unwrap() {
        let group = group.unwrap().path();
        for f in std::fs::read_dir(&group).unwrap() {
            let p = f.unwrap().path();
            if p.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let name = format!(
                "{}/{}",
                group.file_name().unwrap().to_string_lossy(),
                p.file_stem().unwrap().to_string_lossy()
            );
            let text = std::fs::read_to_string(&p).unwrap();
            // Cases about lone surrogates are not valid Unicode.
            let Ok(case) = serde_json::from_str::<Value>(&text) else {
                cases.insert(name, Value::Null);
                continue;
            };
            let list = match case {
                Value::Array(a) => a,
                one => vec![one],
            };
            for (i, mut c) in list.into_iter().enumerate() {
                if let Some(file) = c.get("expr-file").and_then(Value::as_str) {
                    c["expr"] = Value::String(std::fs::read_to_string(group.join(file)).unwrap());
                }
                cases.insert(format!("{name}#{i}"), c);
            }
        }
    }
    (cases, datasets)
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            (a - b).abs() <= 1e-10 * a.abs().max(b.abs()).max(1.0)
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        (a, b) => a == b,
    }
}

/// `Err` says what came back instead of what was expected.
fn check(case: &Value, datasets: &Map<String, Value>) -> Result<(), String> {
    let expr = case["expr"].as_str().ok_or("no expression")?;
    let input = match (case.get("data"), case["dataset"].as_str()) {
        (Some(d), _) => Some(d),
        (None, Some(name)) => datasets.get(name),
        _ => None,
    };
    let bindings: Vec<(&str, &Value)> = case["bindings"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    let got = evaluate(
        expr,
        Request {
            input,
            bindings: &bindings,
            now_ms: 1_700_000_000_000,
            limits: Limits {
                depth: case["depth"]
                    .as_u64()
                    .map_or_else(|| Limits::default().depth, |d| d as usize),
                ..Limits::default()
            },
            ..Request::default()
        },
    );
    let code = case["code"]
        .as_str()
        .or_else(|| case["error"]["code"].as_str());
    match (got, code) {
        (Err(e), Some(code)) if e.code == code => Ok(()),
        (Err(e), _) => Err(format!("error {e}")),
        (Ok(v), Some(code)) => Err(format!("{v:?} instead of error {code}")),
        (Ok(None), None) if case["undefinedResult"] == true => Ok(()),
        (Ok(Some(v)), None) if case.get("result").is_some_and(|r| same(r, &v)) => Ok(()),
        (Ok(Some(Value::Array(mut v))), None) if case["unordered"] == true => {
            let mut want = case["result"].as_array().cloned().unwrap_or_default();
            v.sort_by_key(Value::to_string);
            want.sort_by_key(Value::to_string);
            same(&Value::Array(want), &Value::Array(v))
                .then_some(())
                .ok_or_else(|| "different items".into())
        }
        (Ok(v), None) => Err(format!(
            "{} instead of {}",
            v.map_or("undefined".into(), |v| v.to_string()),
            case.get("result")
                .map_or("undefined".into(), Value::to_string)
        )),
    }
}

#[test]
fn the_vendored_cases_pass() {
    let file = read(Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/jsonata-cases.json"
    )));
    let datasets = file["datasets"].as_object().unwrap();
    let failed: Vec<String> = file["cases"]
        .as_object()
        .unwrap()
        .iter()
        .filter_map(|(name, c)| check(c, datasets).err().map(|e| format!("{name}: {e}")))
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
#[ignore = "needs JSONATA_SUITE"]
fn the_full_suite() {
    let dir = std::env::var("JSONATA_SUITE").unwrap();
    let (cases, datasets) = suite(Path::new(&dir));
    let mut failed = Vec::new();
    for (name, c) in &cases {
        if let Err(e) = check(c, &datasets) {
            let e: String = e.chars().take(200).collect();
            let expr: String = c["expr"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect();
            failed.push(format!("{name}: {expr:?}: {e}"));
        }
    }
    println!("{}", failed.join("\n"));
    println!("passed {} of {}", cases.len() - failed.len(), cases.len());
}
