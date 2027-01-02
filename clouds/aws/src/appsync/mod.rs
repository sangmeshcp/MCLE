//! What AppSync's control plane and GraphQL endpoint share: where records are kept and how
//! `APPSYNC_JS` code runs. `runner.js` gives the code its environment.

use bytes::Bytes;
use mcle_runtime::{Flavor, Functions, FunctionsMode, Invocation};
use mcle_sdk::{io::RequestHead, Host, SandboxId, Store};
use serde_json::{json, Value};
use std::time::Duration;

const RUNNER: &str = include_str!("runner.js");

/// Signing name of the control plane and of IAM-authorized GraphQL requests.
pub const SIGNING_NAME: &str = "appsync";
/// Service that answers an API's GraphQL endpoint.
pub const DATA_SERVICE: &str = "appsyncdata";
/// Path prefix the adapter moves an API's endpoint host under.
pub const PREFIX: &str = "/_aws-graphql/";

/// The AWS scalars, which a schema uses without declaring them.
pub const SCALARS: [&str; 8] = [
    "AWSDate",
    "AWSTime",
    "AWSDateTime",
    "AWSTimestamp",
    "AWSEmail",
    "AWSJSON",
    "AWSURL",
    "AWSPhone",
];
pub const IP_SCALAR: &str = "AWSIPAddress";

/// Every AWS scalar name.
pub fn scalars() -> Vec<&'static str> {
    SCALARS.iter().copied().chain([IP_SCALAR]).collect()
}

/// The stored records. Keys start with `{account}/{region}/{apiId}`.
pub struct Records {
    pub apis: Store<Value>,
    pub schemas: Store<Value>,
    pub keys: Store<Value>,
    pub data_sources: Store<Value>,
    pub functions: Store<Value>,
    pub resolvers: Store<Value>,
}

impl Records {
    pub fn new(host: &Host) -> Records {
        let store = |ns| Store::new(host.state.clone(), ns);
        Records {
            apis: store("appsync-apis"),
            schemas: store("appsync-schemas"),
            keys: store("appsync-keys"),
            data_sources: store("appsync-datasources"),
            functions: store("appsync-functions"),
            resolvers: store("appsync-resolvers"),
        }
    }

    /// The record key of the API `api_id`, whatever account and region it is in, with the API.
    pub fn find_api(&self, sb: &SandboxId, api_id: &str) -> Option<(String, Value)> {
        self.apis
            .list(sb, "")
            .into_iter()
            .find(|(k, _)| k.rsplit('/').next() == Some(api_id))
    }
}

/// Moves `<api>.appsync-api.<region>.amazonaws.com` (and `.localhost`) requests under
/// [`PREFIX`], where the GraphQL endpoint is routed.
pub fn rewrite(head: &mut RequestHead) -> bool {
    let name = head
        .host
        .rsplit_once(':')
        .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
        .map_or(head.host.as_str(), |(n, _)| n)
        .to_ascii_lowercase();
    let Some((id, rest)) = name.split_once(".appsync-api.") else {
        return head.path.starts_with(PREFIX);
    };
    let ours = rest == "localhost"
        || rest.ends_with(".localhost")
        || rest.ends_with(".amazonaws.com")
        || format!(".{rest}").ends_with(crate::LOCALSTACK_HOST);
    if !ours || id.is_empty() || id.contains('.') {
        return head.path.starts_with(PREFIX);
    }
    head.path = format!("{PREFIX}{id}{}", head.path);
    true
}

/// The GraphQL URL a client reaches an API at: the `.localhost` host when MCLE is on loopback,
/// otherwise the path form under the public base URL, which needs no DNS.
pub fn graphql_endpoint(public_base: &str, api_id: &str) -> String {
    let base = public_base.trim_end_matches('/');
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", base));
    let authority = rest.split('/').next().unwrap_or(rest);
    let (name, port) = match authority.rsplit_once(':') {
        Some((n, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (n, format!(":{p}")),
        _ => (authority, String::new()),
    };
    if matches!(name, "localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0") {
        format!("{scheme}://{api_id}.appsync-api.localhost{port}/graphql")
    } else {
        format!("{base}{PREFIX}{api_id}/graphql")
    }
}

/// Why code could not be run at all: no Node.js, or `--functions mock`.
#[derive(Debug)]
pub struct Unavailable(pub String);

/// Runs the `request` or `response` handler of `code` on `context`, or with phase `check` only
/// loads it. The answer has `logs` and one of: `result` (with `stash`, and `early` after
/// `runtime.earlyReturn`), `error` (`util.error`), `failed`, or `codeErrors`; `errors` are the
/// appended ones.
pub async fn run(
    host: &Host,
    code: &str,
    phase: &str,
    context: &Value,
) -> Result<Value, Unavailable> {
    let functions = Functions::of(host);
    if functions.mode == FunctionsMode::Mock {
        return Err(Unavailable(
            "MCLE: APPSYNC_JS code does not run with --functions mock.".into(),
        ));
    }
    let payload = json!({ "code": code, "phase": phase, "context": context });
    let invocation = Invocation {
        function: "appsync-js".into(),
        request_id: host.ids.uuid().to_string(),
        runtime: "nodejs22.x".into(),
        handler: "main".into(),
        // Takes the payload and returns the value, and always runs as a process.
        flavor: Flavor::OpenWhisk,
        files: vec![("main.js".into(), Bytes::from_static(RUNNER.as_bytes()))],
        timeout: Duration::from_secs(10),
        payload: Bytes::from(payload.to_string()),
        ..Default::default()
    };
    let out = functions.invoke(&invocation).await;
    if let Some(kind) = &out.error {
        let detail = String::from_utf8_lossy(&out.payload);
        return Err(Unavailable(format!(
            "MCLE: APPSYNC_JS code runs in Node.js, which could not be run ({kind}). Install it or set MCLE_NODE. {detail}"
        )));
    }
    serde_json::from_slice(&out.payload)
        .map_err(|e| Unavailable(format!("MCLE: unreadable runner answer: {e}")))
}
