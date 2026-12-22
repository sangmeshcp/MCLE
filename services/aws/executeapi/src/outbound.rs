//! Sends requests to the targets `mcle_cloud_aws::egress` allows. Redirects are returned to
//! the caller, not followed.

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mcle_cloud_aws::egress::Target;
use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::Duration;

const MAX_RESPONSE: usize = 10 * 1024 * 1024;

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

fn uri(t: &Target) -> String {
    let host = match t.dial {
        IpAddr::V6(a) => format!("[{a}]"),
        IpAddr::V4(a) => a.to_string(),
    };
    let q = if t.query.is_empty() {
        String::new()
    } else {
        format!("?{}", t.query)
    };
    format!("http://{host}:{}{}{q}", t.port, t.path)
}

pub async fn send(
    target: &Target,
    method: &str,
    headers: &[(String, String)],
    body: Bytes,
    timeout: Duration,
) -> Result<Response, String> {
    static CLIENT: OnceLock<Client<HttpConnector, Full<Bytes>>> = OnceLock::new();
    let client =
        CLIENT.get_or_init(|| Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>());
    let mut req = http::Request::builder().method(method).uri(uri(target));
    req = req.header("host", &target.authority);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let req = req.body(Full::new(body)).map_err(|e| e.to_string())?;
    let exchange = async {
        let resp = client.request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect();
        let body = Limited::new(resp.into_body(), MAX_RESPONSE)
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        Ok(Response {
            status,
            headers,
            body,
        })
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| "timed out".to_string())?
}
