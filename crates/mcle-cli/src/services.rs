//! `mcle services`: fidelity levels of what this build contains.

use mcle_core::CoreOptions;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::ExitCode;

struct Service {
    cloud: String,
    name: &'static str,
    display: &'static str,
    ops: Vec<Value>,
    levels: BTreeMap<String, u32>,
}

fn collect(filter: Option<&str>) -> Result<Vec<Service>, String> {
    let (cloud, service) = match filter {
        None => (None, None),
        Some(f) => match f.split_once('/') {
            Some((c, s)) => (Some(c), Some(s)),
            None => (Some(f), None),
        },
    };
    let host = mcle_core::build_host(&CoreOptions::default())?;
    let clouds: Vec<String> = cloud.iter().map(|c| c.to_string()).collect();
    let mut out: Vec<Service> = mcle_bundle::plugins(&host, &clouds)
        .services
        .iter()
        .filter(|s| service.is_none_or(|n| s.manifest().name == n))
        .map(|s| {
            let m = s.manifest();
            let mut levels = BTreeMap::new();
            let ops = s
                .ops()
                .iter()
                .map(|op| {
                    *levels.entry(op.level.to_string()).or_default() += 1;
                    json!({
                        "name": op.name,
                        "level": op.level,
                        "plane": op.plane,
                        "iam_action": op.iam_action.0,
                    })
                })
                .collect();
            Service {
                cloud: m.cloud.to_string(),
                name: m.name,
                display: m.display,
                ops,
                levels,
            }
        })
        .collect();
    if out.is_empty() {
        return Err(format!(
            "no service in this build matches `{}`",
            filter.unwrap_or("")
        ));
    }
    out.sort_by(|a, b| (&a.cloud, a.name).cmp(&(&b.cloud, b.name)));
    Ok(out)
}

fn print(services: &[Service], one: bool, json_output: bool) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    if json_output {
        let doc: Vec<Value> = services
            .iter()
            .map(|s| {
                json!({
                    "cloud": s.cloud,
                    "service": s.name,
                    "display": s.display,
                    "levels": s.levels,
                    "ops": s.ops,
                })
            })
            .collect();
        return writeln!(out, "{}", Value::Array(doc));
    }
    for s in services {
        let levels: Vec<String> = s.levels.iter().map(|(l, n)| format!("{l}={n}")).collect();
        writeln!(out, "{}/{}  {}", s.cloud, s.name, levels.join(" "))?;
        if one {
            for op in &s.ops {
                writeln!(
                    out,
                    "  {}  {}",
                    op["level"].as_str().unwrap_or("-"),
                    op["name"].as_str().unwrap_or("-")
                )?;
            }
        }
    }
    Ok(())
}

pub fn run(filter: Option<&str>, json_output: bool) -> ExitCode {
    let services = match collect(filter) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("mcle: {e}");
            return ExitCode::from(crate::EXIT_CONFIG);
        }
    };
    let one = filter.is_some_and(|f| f.contains('/'));
    match print(&services, one, json_output) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
            eprintln!("mcle: {e}");
            ExitCode::FAILURE
        }
        _ => ExitCode::SUCCESS,
    }
}
