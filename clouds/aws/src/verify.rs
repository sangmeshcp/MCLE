//! SigV4 checks for access keys and temporary credentials the emulator issued
//! (`MCLE_VERIFY_SIGNATURES=1`). Requests signed with any other key id are accepted.

use crate::{keys, sessions};
use mcle_identity::verify::{self, hex, hmac_sha256, sha256};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::util::{percent_decode, percent_encode};
use mcle_sdk::{CloudError, CloudId, Host, OpInput, OpMeta, PipelineLayer, RequestContext};
use std::sync::Arc;

const ALGORITHM: &str = "AWS4-HMAC-SHA256";

pub fn signature_layer(host: &Host) -> Option<Arc<dyn PipelineLayer>> {
    verify::enabled().then(|| Arc::new(SigV4Check { host: host.clone() }) as _)
}

struct SigV4Check {
    host: Host,
}

/// The parts of a signed request a signature covers, from the header or the query.
struct Signed<'a> {
    access_key: &'a str,
    /// `date/region/service/aws4_request`.
    scope: &'a str,
    headers: &'a str,
    signature: &'a str,
    presigned: bool,
}

fn signed(input: &OpInput) -> Option<Signed<'_>> {
    if let Some(rest) = input
        .header("authorization")
        .and_then(|a| a.strip_prefix(ALGORITHM))
    {
        let part = |name: &str| {
            rest.split(',')
                .find_map(|p| p.trim().strip_prefix(name))
                .unwrap_or_default()
        };
        let (access_key, scope) = part("Credential=").split_once('/')?;
        return Some(Signed {
            access_key,
            scope,
            headers: part("SignedHeaders="),
            signature: part("Signature="),
            presigned: false,
        });
    }
    if input.query("X-Amz-Algorithm") != Some(ALGORITHM) {
        return None;
    }
    let (access_key, scope) = input.query("X-Amz-Credential")?.split_once('/')?;
    Some(Signed {
        access_key,
        scope,
        headers: input.query("X-Amz-SignedHeaders").unwrap_or_default(),
        signature: input.query("X-Amz-Signature").unwrap_or_default(),
        presigned: true,
    })
}

fn encode_path(path: &str) -> String {
    let encoded: Vec<String> = path.split('/').map(percent_encode).collect();
    encoded.join("/")
}

fn canonical_query(query: &str) -> String {
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| p.split_once('=').unwrap_or((p, "")))
        .filter(|(k, _)| *k != "X-Amz-Signature")
        .map(|(k, v)| {
            let again = |s: &str| percent_encode(&percent_decode(s));
            (again(k), again(v))
        })
        .collect();
    pairs.sort();
    let pairs: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
    pairs.join("&")
}

fn canonical_headers(input: &OpInput, names: &str) -> String {
    let mut out = String::new();
    for name in names.split(';') {
        let values: Vec<String> = input
            .headers
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        out.push_str(&format!("{name}:{}\n", values.join(",")));
    }
    out
}

fn mismatch(ctx: &RequestContext) -> CloudError {
    // JSON services name it differently and answer 400.
    let json = ctx.protocol.to_ascii_lowercase().contains("json");
    let mut err = CloudError::new(
        ErrorKind::AccessDenied,
        "The request signature we calculated does not match the signature you provided. Check \
         your AWS Secret Access Key and signing method. Consult the service documentation for \
         details.",
    )
    .with_code(if json {
        "InvalidSignatureException"
    } else {
        "SignatureDoesNotMatch"
    });
    err.http_status = if json && ctx.service != "lambda" {
        400
    } else {
        403
    };
    err
}

impl SigV4Check {
    fn secret(&self, access_key: &str) -> Option<String> {
        sessions::lookup(&self.host, access_key)
            .map(|s| s.secret_access_key)
            .or_else(|| keys::lookup(&self.host, access_key).map(|k| k.secret_access_key))
    }

    fn check(&self, ctx: &RequestContext, input: &OpInput) -> Result<(), CloudError> {
        let Some(s) = signed(input) else {
            return Ok(());
        };
        let Some(secret) = self.secret(s.access_key) else {
            return Ok(());
        };
        let mut scope = s.scope.split('/');
        let (Some(date), Some(region), Some(service)) = (scope.next(), scope.next(), scope.next())
        else {
            return Err(mismatch(ctx));
        };
        let at = if s.presigned {
            input.query("X-Amz-Date")
        } else {
            input.header("x-amz-date").or_else(|| input.header("date"))
        };
        let s3 = service.starts_with("s3");
        let body_hash = || hex(&sha256(&input.raw));
        let declared = input
            .header("x-amz-content-sha256")
            .or_else(|| input.query("X-Amz-Content-Sha256"));
        if let Some(d) = declared.filter(|d| d.len() == 64 && s3) {
            if !s.presigned && !d.eq_ignore_ascii_case(&body_hash()) {
                return Err(CloudError::invalid(
                    "The provided 'x-amz-content-sha256' header does not match what was computed.",
                )
                .with_code("XAmzContentSHA256Mismatch"));
            }
        }
        let payload = match declared {
            Some(d) => d.to_string(),
            None if s.presigned && s3 => "UNSIGNED-PAYLOAD".into(),
            None => body_hash(),
        };
        let target = input.header(verify::TARGET_HEADER).unwrap_or(&input.path);
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        // S3 signs the path as sent; every other service encodes it once more. An S3 client
        // may send characters bare that it encoded to sign.
        let paths = if s3 {
            vec![path.to_string(), encode_path(&percent_decode(path))]
        } else {
            vec![encode_path(path)]
        };
        let headers = canonical_headers(input, s.headers);
        let query = canonical_query(query);
        let mut key = format!("AWS4{secret}").into_bytes();
        for part in [date, region, service, "aws4_request"] {
            key = hmac_sha256(&key, part.as_bytes());
        }
        let matches = paths.iter().any(|path| {
            let request = format!(
                "{}\n{path}\n{query}\n{headers}\n{}\n{payload}",
                input.method, s.headers
            );
            let to_sign = format!(
                "{ALGORITHM}\n{}\n{}\n{}",
                at.unwrap_or_default(),
                s.scope,
                hex(&sha256(request.as_bytes()))
            );
            hex(&hmac_sha256(&key, to_sign.as_bytes())) == s.signature
        });
        if matches {
            Ok(())
        } else {
            Err(mismatch(ctx))
        }
    }
}

#[async_trait::async_trait]
impl PipelineLayer for SigV4Check {
    fn name(&self) -> &'static str {
        "aws-signatures"
    }

    async fn before(
        &self,
        ctx: &RequestContext,
        _meta: &OpMeta,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        if ctx.cloud != CloudId::AWS
            || input.header(mcle_sdk::DEPTH_HEADER).is_some()
            || verify::is_replay(&input.headers)
        {
            return Ok(());
        }
        self.check(ctx, input)
    }
}
