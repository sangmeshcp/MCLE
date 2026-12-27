//! `mcle parity check`: a recording sent to a fresh emulator (RFC 0019).

use crate::{start_server, stop, Failure, ServerArgs};
use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use clap::{Parser, Subcommand};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mcle_parity::check::{Difference, Replay, Seeds};
use mcle_parity::codec::{encode_segment, Message};
use mcle_parity::fixture::Fixture;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum ParityCmd {
    /// Send the recorded calls to a fresh emulator and list where its answers differ.
    Check { file: PathBuf },
}

#[derive(Parser)]
struct Fresh {
    #[command(flatten)]
    server: ServerArgs,
}

/// An emulator that takes nothing from this environment, at the recording's time.
fn fresh(cloud: &str, clock: &str) -> Result<ServerArgs> {
    let clock = format!("fixed:{clock}");
    let mut a = Fresh::try_parse_from([
        "mcle",
        "--port=0",
        "--bind=127.0.0.1",
        "--iam=audit",
        "--seed=0",
        "--no-tls",
        "--no-kafka",
        "--no-amqp",
        "--no-registry",
        "--no-dns",
        "--clouds",
        cloud,
        "--clock",
        &clock,
    ])?
    .server;
    a.public_host = None;
    a.port_file = None;
    a.state_import = None;
    a.faults = None;
    a.seed_file = None;
    a.init_dir = None;
    a.sidecars = None;
    a.kubernetes = false;
    a.otlp_endpoint = None;
    a.compat = None;
    a.lro_delay_ms = 0;
    a.persist = crate::persist::PersistArgs::none();
    Ok(a)
}

async fn send(address: std::net::SocketAddr, host: &str, message: Message) -> Result<Message> {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let query: Vec<String> = message
        .query
        .iter()
        .map(|(k, v)| match v.is_empty() {
            true => encode_segment(k, false),
            false => format!("{}={}", encode_segment(k, false), encode_segment(v, false)),
        })
        .collect();
    let mut url = format!("http://{address}{}", message.path);
    if !query.is_empty() {
        url = format!("{url}?{}", query.join("&"));
    }
    let mut request = http::Request::builder()
        .method(message.method.as_str())
        .uri(url)
        .header("host", host);
    for (k, v) in &message.headers {
        // The body sent here sets its own length.
        if k != "host" && k != "content-length" {
            request = request.header(k.as_str(), v.as_str());
        }
    }
    let response = client
        .request(request.body(Full::new(Bytes::from(message.body)))?)
        .await
        .context("sending to the emulator")?;
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(k, v)| {
            let value = String::from_utf8_lossy(v.as_bytes()).into_owned();
            (k.as_str().to_string(), value)
        })
        .collect();
    let body = response.into_body().collect().await?.to_bytes().to_vec();
    Ok(Message {
        status,
        headers,
        body,
        ..Message::default()
    })
}

async fn replay(fixture: &Fixture) -> Result<(Vec<Difference>, Vec<String>)> {
    let args = fresh(&fixture.header.cloud, &fixture.header.recorded)?;
    let running = start_server(&args, 0).await.map_err(|f| match f {
        Failure::Config(m) | Failure::Bind(m) => anyhow!(m),
    })?;
    let gw = running.gateway.clone();
    let address = running.addr;
    let env: Vec<(String, String)> = gw
        .adapters()
        .iter()
        .flat_map(|a| a.env(&format!("http://{address}")))
        .collect();
    let get = |name: &str| {
        env.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let seeds = Seeds {
        account: gw.host().config().aws_account,
        project: get("GOOGLE_CLOUD_PROJECT"),
        subscription: get("AZURE_SUBSCRIPTION_ID"),
        tenancy: get("OCI_TENANCY"),
        base_url: format!("http://{address}"),
    };
    let result = async {
        let mut replay = Replay::new(fixture, seeds).map_err(|e| anyhow!(e))?;
        let mut at = 0;
        for (i, entry) in fixture.entries.iter().enumerate() {
            let passed = entry.at.saturating_sub(at);
            at = entry.at.max(at);
            gw.host()
                .clock
                .advance(time::Duration::milliseconds(passed.try_into()?));
            let request = replay.request(entry).map_err(|e| anyhow!(e))?;
            let answer = send(address, &request.host, request.message).await?;
            replay.compare(i, entry, &answer).map_err(|e| anyhow!(e))?;
        }
        anyhow::Ok(replay.finish(fixture))
    }
    .await;
    stop(running).await;
    result
}

async fn check(file: &Path) -> Result<bool> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let fixture = Fixture::parse(&text).map_err(|e| anyhow!(e))?;
    // A committed recording is held to the same rule as a new one.
    mcle_parity::scan::check(&fixture, &Default::default()).map_err(|e| anyhow!(e))?;
    if fixture.entries.is_empty() {
        bail!("{} holds no calls", file.display());
    }
    let (differences, unused) = replay(&fixture).await?;
    for d in &differences {
        println!("{d}");
    }
    for u in &unused {
        println!("{u}");
    }
    println!(
        "{}: {} calls, {} differences",
        file.display(),
        fixture.entries.len(),
        differences.len()
    );
    Ok(differences.is_empty() && unused.is_empty())
}

pub async fn run(cmd: ParityCmd) -> ExitCode {
    let ParityCmd::Check { file } = cmd;
    match check(&file).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("mcle: {e:#}");
            ExitCode::from(crate::EXIT_CONFIG)
        }
    }
}
