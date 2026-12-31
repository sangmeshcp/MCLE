//! `mcle inspect`: what the code under test sent to the emulator.

use crate::client;
use crate::daemon::{self, TargetArgs};
use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::Value;
use std::process::ExitCode;

#[derive(Args, Clone)]
pub struct Common {
    #[command(flatten)]
    target: TargetArgs,
    /// Sandbox to read (default: the default sandbox).
    #[arg(long, env = "MCLE_SANDBOX")]
    sandbox: Option<String>,
    /// Print the JSON the management API returns.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Clone)]
pub struct Filter {
    #[arg(long)]
    cloud: Option<String>,
    #[arg(long)]
    service: Option<String>,
    /// Queue, stream or function name.
    #[arg(long = "resource")]
    resource: Option<String>,
}

impl Filter {
    fn path(&self, endpoint: &str, limit: usize) -> String {
        let mut path = format!("/_mcle/{endpoint}?limit={limit}");
        for (k, v) in [
            ("cloud", &self.cloud),
            ("service", &self.service),
            ("name", &self.resource),
        ] {
            if let Some(v) = v {
                path.push_str(&format!("&{k}={}", encode(v)));
            }
        }
        path
    }
}

#[derive(Subcommand)]
pub enum InspectCmd {
    /// Recent API calls, oldest first.
    Requests {
        #[command(flatten)]
        common: Common,
        #[arg(long)]
        cloud: Option<String>,
        #[arg(long)]
        service: Option<String>,
        #[arg(long)]
        op: Option<String>,
        /// Show at most this many of the newest calls.
        #[arg(long, default_value = "100")]
        limit: usize,
    },
    /// Contents of queues, subscriptions and streams, without consuming them.
    Messages {
        #[command(flatten)]
        common: Common,
        #[command(flatten)]
        filter: Filter,
        /// Newest messages shown per queue or stream.
        #[arg(long, default_value = "100")]
        limit: usize,
    },
    /// Function calls with their payloads, results and errors.
    Invocations {
        #[command(flatten)]
        common: Common,
        #[command(flatten)]
        filter: Filter,
        #[arg(long, default_value = "100")]
        limit: usize,
    },
    /// Email and SMS the emulator accepted. Nothing is ever delivered.
    Mailbox {
        #[command(flatten)]
        common: Common,
        /// Only messages with a recipient containing this.
        #[arg(long)]
        to: Option<String>,
    },
}

#[derive(Args, Clone)]
pub struct FnLogs {
    /// Function name, or its ARN or ID.
    function: String,
    #[command(flatten)]
    common: Common,
    /// Only calls of this cloud's function.
    #[arg(long)]
    cloud: Option<String>,
    /// Keep printing new calls until the instance stops.
    #[arg(short, long)]
    follow: bool,
}

/// The newest calls `/_mcle/invocations` keeps.
const HISTORY: usize = 200;

async fn fn_logs_inner(args: FnLogs) -> Result<()> {
    let filter = Filter {
        cloud: args.cloud,
        service: None,
        resource: Some(args.function.clone()),
    };
    let path = filter.path("invocations", HISTORY);
    let mut seen = std::collections::HashSet::new();
    let mut first = true;
    loop {
        let body = match fetch(&args.common, &path).await {
            Ok(body) => body,
            Err(_) if !first => return Ok(()),
            Err(e) => return Err(e),
        };
        let rows: Vec<Value> = serde_json::from_str(&body).context("reading the response")?;
        if rows.is_empty() && first {
            eprintln!("mcle: no calls of `{}` are recorded", args.function);
        }
        for r in rows {
            if !seen.insert(text(&r, "request_id").to_string()) {
                continue;
            }
            if args.common.json {
                println!("{r}");
                continue;
            }
            println!(
                "== {}  {}/{} {}  {}  {}  {}ms",
                text(&r, "time"),
                text(&r, "cloud"),
                text(&r, "service"),
                text(&r, "name"),
                text(&r, "request_id"),
                r["error"].as_str().unwrap_or("ok"),
                r["duration_ms"],
            );
            let logs = r["logs"].as_str().unwrap_or_default();
            if !logs.is_empty() {
                println!("{}", logs.trim_end());
            }
        }
        first = false;
        if !args.follow {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

pub async fn fn_logs(args: FnLogs) -> ExitCode {
    match fn_logs_inner(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mcle: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn encode(v: &str) -> String {
    v.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

async fn fetch(common: &Common, path: &str) -> Result<String> {
    let url = format!("{}{path}", daemon::target(&common.target)?.url);
    let headers: Vec<(String, String)> = common
        .sandbox
        .iter()
        .map(|s| ("x-mcle-sandbox".to_string(), s.clone()))
        .collect();
    match client::request("GET", &url, &headers, Vec::new()).await? {
        (200, body) => Ok(body),
        (status, body) => bail!("HTTP {status}: {}", body.trim_end()),
    }
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("-")
}

async fn run_inner(cmd: InspectCmd) -> Result<()> {
    match cmd {
        InspectCmd::Requests {
            common,
            cloud,
            service,
            op,
            limit,
        } => {
            let mut path = format!("/_mcle/requests?limit={limit}");
            for (k, v) in [("cloud", cloud), ("service", service), ("op", op)] {
                if let Some(v) = v {
                    path.push_str(&format!("&{k}={}", encode(&v)));
                }
            }
            let body = fetch(&common, &path).await?;
            if common.json {
                println!("{body}");
                return Ok(());
            }
            let rows: Vec<Value> = serde_json::from_str(&body).context("reading the response")?;
            for r in rows {
                println!(
                    "{}  {}/{} {}  {} {}  {}ms  {}",
                    text(&r, "time"),
                    text(&r, "cloud"),
                    text(&r, "service"),
                    text(&r, "op"),
                    r["status"],
                    text(&r, "level"),
                    r["duration_ms"],
                    text(&r, "resource"),
                );
            }
        }
        InspectCmd::Messages {
            common,
            filter,
            limit,
        } => {
            let body = fetch(&common, &filter.path("messages", limit)).await?;
            if common.json {
                println!("{body}");
                return Ok(());
            }
            let rows: Vec<Value> = serde_json::from_str(&body).context("reading the response")?;
            for r in rows {
                println!(
                    "{}/{}  {}  {}  {}",
                    text(&r, "cloud"),
                    text(&r, "service"),
                    text(&r, "name"),
                    text(&r, "state"),
                    text(&r, "body"),
                );
            }
        }
        InspectCmd::Invocations {
            common,
            filter,
            limit,
        } => {
            let body = fetch(&common, &filter.path("invocations", limit)).await?;
            if common.json {
                println!("{body}");
                return Ok(());
            }
            let rows: Vec<Value> = serde_json::from_str(&body).context("reading the response")?;
            for r in rows {
                println!(
                    "{}  {}/{} {}  {}  {}ms  {} -> {}",
                    text(&r, "time"),
                    text(&r, "cloud"),
                    text(&r, "service"),
                    text(&r, "name"),
                    r["error"].as_str().unwrap_or("ok"),
                    r["duration_ms"],
                    text(&r, "payload"),
                    text(&r, "result"),
                );
            }
        }
        InspectCmd::Mailbox { common, to } => {
            let query = to.map_or_else(String::new, |t| format!("?to={}", encode(&t)));
            let body = fetch(&common, &format!("/_mcle/mailbox{query}")).await?;
            if common.json {
                println!("{body}");
                return Ok(());
            }
            let rows: Vec<Value> = serde_json::from_str(&body).context("reading the response")?;
            for r in rows {
                println!(
                    "{}  {}  {} -> {}  {}",
                    text(&r, "time"),
                    text(&r, "channel"),
                    text(&r, "from"),
                    r["to"],
                    r["subject"].as_str().or(r["text"].as_str()).unwrap_or("-"),
                );
            }
        }
    }
    Ok(())
}

pub async fn run(cmd: InspectCmd) -> ExitCode {
    match run_inner(cmd).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mcle: {e:#}");
            ExitCode::FAILURE
        }
    }
}
