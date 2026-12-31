//! Checks of Azure Storage shared key and SAS signatures for accounts whose keys the emulator
//! handed out, and of bearer tokens it issued itself (`MCLE_VERIFY_SIGNATURES=1`).

use crate::{account_keys, tokens};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use mcle_identity::verify::{self, hmac_matches};
use mcle_sdk::util::percent_decode;
use mcle_sdk::{CloudError, CloudId, Host, OpInput, OpMeta, PipelineLayer, RequestContext};
use std::sync::Arc;

pub fn signature_layer(host: &Host) -> Option<Arc<dyn PipelineLayer>> {
    verify::enabled().then(|| Arc::new(SignatureCheck { host: host.clone() }) as _)
}

struct SignatureCheck {
    host: Host,
}

fn refused() -> CloudError {
    CloudError::access_denied(
        "Server failed to authenticate the request. Make sure the value of Authorization header \
         is formed correctly including the signature.",
    )
    .with_code("AuthenticationFailed")
}

fn target(input: &OpInput) -> (&str, &str) {
    let target = input.header(verify::TARGET_HEADER).unwrap_or(&input.path);
    target.split_once('?').unwrap_or((target, ""))
}

/// The account a storage request addresses: the first host label of an endpoint such as
/// `acct.blob.core.windows.net`, else the first path segment.
fn account(input: &OpInput) -> Option<&str> {
    let host = input.header("host").unwrap_or_default();
    let mut labels = host.split('.');
    let first = labels.next().unwrap_or_default();
    match labels.next() {
        Some("blob" | "queue" | "table" | "dfs" | "file") => Some(first),
        _ => target(input).0.split('/').find(|s| !s.is_empty()),
    }
}

/// Azure orders header names with hyphens ignored; plain byte order differs for some names.
fn collation(name: &str) -> (String, &str) {
    let letters = name
        .chars()
        .filter(|c| *c != '-')
        .map(|c| if c == '_' { ' ' } else { c })
        .collect();
    (letters, name)
}

fn canonical_headers(input: &OpInput, ignoring_hyphens: bool) -> String {
    let mut headers: Vec<(&str, &str)> = input
        .headers
        .iter()
        .filter(|(k, _)| k.starts_with("x-ms-"))
        .map(|(k, v)| (k.as_str(), v.trim()))
        .collect();
    if ignoring_hyphens {
        headers.sort_by_key(|(k, _)| collation(k));
    } else {
        headers.sort_unstable_by_key(|(k, _)| *k);
    }
    headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect()
}

/// `/account` and the path as sent, then the query parameters that `keep` accepts.
fn canonical_resource(input: &OpInput, account: &str, keep: impl Fn(&str) -> bool) -> String {
    let (path, query) = target(input);
    let mut params: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let name = percent_decode(k).to_ascii_lowercase();
        if keep(&name) {
            params.entry(name).or_default().push(percent_decode(v));
        }
    }
    let mut out = format!("/{account}{path}");
    for (k, mut values) in params {
        values.sort();
        out.push_str(&format!("\n{k}:{}", values.join(",")));
    }
    out
}

/// The strings a `SharedKey` or `SharedKeyLite` request may have signed.
fn shared_key_strings(input: &OpInput, account: &str, table: bool, lite: bool) -> Vec<String> {
    let header = |name: &str| input.header(name).unwrap_or_default();
    let (method, md5, kind) = (&input.method, header("content-md5"), header("content-type"));
    let date = || match input.header("x-ms-date") {
        Some(d) => d,
        None => header("date"),
    };
    if table {
        // The table service names only `comp` of the query.
        let mut resource = canonical_resource(input, account, |_| false);
        if let Some(comp) = input.query("comp") {
            resource.push_str(&format!("?comp={comp}"));
        }
        return vec![if lite {
            format!("{}\n{resource}", date())
        } else {
            format!("{method}\n{md5}\n{kind}\n{}\n{resource}", date())
        }];
    }
    // `Date` is left empty when `x-ms-date` carries it.
    let plain_date = match input.header("x-ms-date") {
        Some(_) => "",
        None => header("date"),
    };
    [false, true]
        .into_iter()
        .map(|ignoring_hyphens| {
            let headers = canonical_headers(input, ignoring_hyphens);
            if lite {
                let mut resource = canonical_resource(input, account, |_| false);
                if let Some(comp) = input.query("comp") {
                    resource.push_str(&format!("?comp={comp}"));
                }
                return format!("{method}\n{md5}\n{kind}\n{plain_date}\n{headers}{resource}");
            }
            let length = match header("content-length") {
                "0" => "",
                n => n,
            };
            let standard = [
                method.as_str(),
                header("content-encoding"),
                header("content-language"),
                length,
                md5,
                kind,
                plain_date,
                header("if-modified-since"),
                header("if-match"),
                header("if-none-match"),
                header("if-unmodified-since"),
                header("range"),
            ]
            .join("\n");
            let resource = canonical_resource(input, account, |_| true);
            format!("{standard}\n{headers}{resource}")
        })
        .collect()
}

/// The string a service or account SAS of version `sv` signed, for the resource paths the
/// request may address. `None` for a form that is not checked (user delegation).
fn sas_strings(input: &OpInput, account: &str, service: &str) -> Option<Vec<String>> {
    if input.query("skoid").is_some() {
        return None;
    }
    let get = |name: &str| input.query(name).unwrap_or_default();
    let version = get("sv");
    let lines =
        |names: &[&str]| -> String { names.iter().map(|n| get(n).to_string() + "\n").collect() };
    if input.query("ss").is_some() {
        let scopes = if version >= "2020-12-06" { "ses" } else { "" };
        let mut out = format!(
            "{account}\n{}",
            lines(&["sp", "ss", "srt", "st", "se", "sip", "spr", "sv"])
        );
        if !scopes.is_empty() {
            out.push_str(&lines(&[scopes]));
        }
        return Some(vec![out]);
    }
    let path = percent_decode(target(input).0);
    let mut segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments
        .first()
        .is_some_and(|s| s.eq_ignore_ascii_case(account))
    {
        segments.remove(0);
    }
    let head = lines(&["sp", "st", "se"]);
    let tail = |resource: String, rest: &[&str]| {
        let mut out = format!("{head}{resource}\n{}", lines(&["si", "sip", "spr", "sv"]));
        out.push_str(&lines(rest));
        out.pop();
        out
    };
    let response = ["rscc", "rscd", "rsce", "rscl", "rsct"];
    Some(match service {
        "blob" => {
            let depth = match get("sr") {
                "c" => 1,
                "d" => 1 + get("sdd").parse().unwrap_or(0),
                _ => segments.len(),
            };
            let name = segments[..depth.min(segments.len())].join("/");
            let resource = format!("/blob/{account}/{name}");
            let mut rest = Vec::new();
            if version >= "2018-11-09" {
                rest.push("sr");
                // The snapshot or version the token is for.
                rest.push(if get("sr") == "bv" {
                    "versionid"
                } else {
                    "snapshot"
                });
            }
            if version >= "2020-12-06" {
                rest.push("ses");
            }
            rest.extend(response);
            vec![tail(resource, &rest)]
        }
        "queue" => {
            let queue = segments.first().copied().unwrap_or_default();
            vec![tail(format!("/queue/{account}/{queue}"), &[])]
        }
        "tables" => {
            let table = segments.first().copied().unwrap_or_default();
            let table = table
                .split('(')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let resource = format!("/table/{account}/{table}");
            vec![tail(resource, &["spk", "srk", "epk", "erk"])]
        }
        _ => return None,
    })
}

impl SignatureCheck {
    fn signed_by_account(
        &self,
        ctx: &RequestContext,
        account: &str,
        strings: &[String],
        signature: &str,
    ) -> Result<(), CloudError> {
        let keys = account_keys::lookup(&self.host, &ctx.sandbox, account);
        if keys.is_empty() {
            return Ok(());
        }
        let signature = STANDARD.decode(signature).map_err(|_| refused())?;
        let matches = keys
            .iter()
            .filter_map(|k| STANDARD.decode(k).ok())
            .any(|k| {
                strings
                    .iter()
                    .any(|s| hmac_matches(&k, s.as_bytes(), &signature))
            });
        if matches {
            Ok(())
        } else {
            Err(refused())
        }
    }

    fn check(&self, ctx: &RequestContext, input: &OpInput) -> Result<(), CloudError> {
        let Some(authorization) = input.header("authorization") else {
            let (Some(signature), Some(_)) = (input.query("sig"), input.query("sv")) else {
                return Ok(());
            };
            let Some(account) = account(input) else {
                return Ok(());
            };
            return match sas_strings(input, account, &ctx.service) {
                Some(strings) => self.signed_by_account(ctx, account, &strings, signature),
                None => Ok(()),
            };
        };
        if let Some(token) = mcle_identity::bearer(authorization) {
            return if tokens::accepts(token) {
                Ok(())
            } else {
                Err(CloudError::new(
                    mcle_sdk::error::ErrorKind::Unauthenticated,
                    "The access token is invalid.",
                )
                .with_code("InvalidAuthenticationToken"))
            };
        }
        let (scheme, credential) = authorization.split_once(' ').unwrap_or_default();
        let lite = match scheme {
            "SharedKey" => false,
            "SharedKeyLite" => true,
            _ => return Ok(()),
        };
        let (account, signature) = credential.split_once(':').ok_or_else(refused)?;
        let strings = shared_key_strings(input, account, ctx.service == "tables", lite);
        self.signed_by_account(ctx, account, &strings, signature)
    }
}

#[async_trait::async_trait]
impl PipelineLayer for SignatureCheck {
    fn name(&self) -> &'static str {
        "azure-signatures"
    }

    async fn before(
        &self,
        ctx: &RequestContext,
        _meta: &OpMeta,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        if ctx.cloud != CloudId::AZURE || input.header(mcle_sdk::DEPTH_HEADER).is_some() {
            return Ok(());
        }
        self.check(ctx, input)
    }
}
