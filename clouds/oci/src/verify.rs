//! Checks of OCI request signatures made with an uploaded API key
//! (`MCLE_VERIFY_SIGNATURES=1`). Other key ids, session tokens included, are accepted.

use crate::identity;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use mcle_identity::verify::{self, sha256};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::util::percent_encode;
use mcle_sdk::{CloudError, CloudId, Host, OpInput, OpMeta, PipelineLayer, RequestContext};
use ring::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256};
use rsa::pkcs8::DecodePublicKey;
use rsa::traits::PublicKeyParts;
use std::sync::Arc;

pub fn signature_layer(host: &Host) -> Option<Arc<dyn PipelineLayer>> {
    verify::enabled().then(|| Arc::new(SignatureCheck { host: host.clone() }) as _)
}

struct SignatureCheck {
    host: Host,
}

fn refused() -> CloudError {
    CloudError::new(
        ErrorKind::Unauthenticated,
        "The required information to complete authentication was not provided or was incorrect.",
    )
    .with_code("NotAuthenticated")
}

/// `name="value"` of the `Signature` authorization scheme.
fn parameter<'a>(authorization: &'a str, name: &str) -> Option<&'a str> {
    let at = authorization.find(&format!("{name}=\""))? + name.len() + 2;
    authorization[at..].split('"').next()
}

impl SignatureCheck {
    fn check(&self, ctx: &RequestContext, input: &OpInput) -> Result<(), CloudError> {
        let Some(authorization) = input
            .header("authorization")
            .filter(|a| a.starts_with("Signature "))
        else {
            return Ok(());
        };
        let key_id = parameter(authorization, "keyId").unwrap_or_default();
        let mut parts = key_id.split('/');
        let (Some(_tenancy), Some(user), Some(fingerprint)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return Ok(());
        };
        let record =
            identity::store(&self.host).get(&ctx.sandbox, &format!("apiKey/{user}/{fingerprint}"));
        let Some(key) = record
            .as_ref()
            .and_then(|r| r["keyValue"].as_str())
            .and_then(|pem| rsa::PublicKey::from_public_key_pem(pem.trim()).ok())
        else {
            return Ok(());
        };
        let (n, e) = (key.n_bytes(), key.e_bytes());
        let public = RsaPublicKeyComponents {
            n: n.as_ref(),
            e: e.as_ref(),
        };
        let names = parameter(authorization, "headers").unwrap_or("date");
        let signature = parameter(authorization, "signature")
            .and_then(|s| STANDARD.decode(s).ok())
            .ok_or_else(refused)?;
        // A signature that leaves out the target could be moved to another request.
        if !names.split(' ').any(|n| n == "(request-target)") {
            return Err(refused());
        }
        if let Some(declared) = input.header("x-content-sha256") {
            if declared != STANDARD.encode(sha256(&input.raw)) {
                return Err(refused());
            }
        }
        let target = input.header(verify::TARGET_HEADER).unwrap_or(&input.path);
        let method = input.method.to_ascii_lowercase();
        let matches = targets(target).iter().any(|target| {
            let lines: Vec<String> = names
                .split(' ')
                .map(|name| match name {
                    "(request-target)" => format!("{name}: {method} {target}"),
                    _ => format!("{name}: {}", input.header(name).unwrap_or_default().trim()),
                })
                .collect();
            public
                .verify(
                    &RSA_PKCS1_2048_8192_SHA256,
                    lines.join("\n").as_bytes(),
                    &signature,
                )
                .is_ok()
        });
        if matches {
            Ok(())
        } else {
            Err(refused())
        }
    }
}

/// The target as sent, and with its query spaces written the other way: SDKs sign one form and
/// some HTTP libraries send the other.
fn targets(target: &str) -> Vec<String> {
    let Some((path, query)) = target.split_once('?') else {
        return vec![target.to_string()];
    };
    let encoded: Vec<String> = mcle_sdk::util::parse_query(query)
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect();
    vec![
        target.to_string(),
        format!("{path}?{}", query.replace('+', "%20")),
        format!("{path}?{}", query.replace("%20", "+")),
        format!("{path}?{}", encoded.join("&")),
    ]
}

#[async_trait::async_trait]
impl PipelineLayer for SignatureCheck {
    fn name(&self) -> &'static str {
        "oci-signatures"
    }

    async fn before(
        &self,
        ctx: &RequestContext,
        _meta: &OpMeta,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        if ctx.cloud != CloudId::OCI
            || input.header(mcle_sdk::DEPTH_HEADER).is_some()
            || verify::is_replay(&input.headers)
        {
            return Ok(());
        }
        self.check(ctx, input)
    }
}
