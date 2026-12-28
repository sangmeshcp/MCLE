//! MCLE's AWS services and Acme Notes on one port: `cargo run -- [port]` (default 4700).
use acme_notes::AcmeNotes;
use mcle_core::CoreOptions;
use mcle_gateway::{Gateway, GatewayConfig};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port: u16 = match std::env::args().nth(1) {
        Some(p) => p.parse()?,
        None => 4700,
    };
    let mut options = CoreOptions::default();
    options.config.public_base_url = format!("http://127.0.0.1:{port}");
    let host = mcle_core::build_host(&options)?;
    let mut plugins = mcle_bundle::plugins(&host, &["aws".into()]);
    plugins.services.push(Arc::new(AcmeNotes::new(&host)));
    let gateway = Gateway::new(host, plugins, GatewayConfig::default());
    let running = gateway.serve(([127, 0, 0, 1], port).into()).await?;
    println!("listening on http://{}", running.addr);
    tokio::signal::ctrl_c().await?;
    running.shutdown().await;
    Ok(())
}
