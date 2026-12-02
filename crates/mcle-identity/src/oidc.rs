//! External OIDC tokens (CI providers, Kubernetes) presented to federation endpoints.
//!
//! By default any well-formed JWT is accepted. With `MCLE_OIDC_JWKS` pointing at a JSON
//! file `{"<issuer>": <JWKS object or path to a JWKS file>, ...}`, tokens must come from a
//! listed issuer, carry a valid RS256/ES256 signature from that JWKS, and be unexpired.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use serde_json::{Map, Value};
use std::sync::OnceLock;

pub type Jwks = Map<String, Value>;

fn load(path: &str) -> Result<Jwks, String> {
    let read = |p: &str| -> Result<Value, String> {
        let s = std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?;
        serde_json::from_str(&s).map_err(|e| format!("{p}: {e}"))
    };
    let Value::Object(map) = read(path)? else {
        return Err(format!("{path}: expected an object of issuer -> JWKS"));
    };
    map.into_iter()
        .map(|(iss, v)| {
            Ok((
                iss,
                if let Value::String(p) = v {
                    read(&p)?
                } else {
                    v
                },
            ))
        })
        .collect()
}

/// Trusted issuers from `MCLE_OIDC_JWKS`, loaded once. `None` when unset.
pub fn configured() -> Option<&'static Result<Jwks, String>> {
    static CFG: OnceLock<Option<Result<Jwks, String>>> = OnceLock::new();
    CFG.get_or_init(|| std::env::var("MCLE_OIDC_JWKS").ok().map(|p| load(&p)))
        .as_ref()
}

/// Claims of an external OIDC token, verified when `MCLE_OIDC_JWKS` is set.
pub fn federated_claims(token: &str, now: i64) -> Result<Value, String> {
    match configured() {
        None => crate::jwt_claims(token).ok_or_else(|| "token is not a JWT".into()),
        Some(Ok(jwks)) => verify(jwks, token, now),
        Some(Err(e)) => Err(format!("MCLE_OIDC_JWKS could not be loaded: {e}")),
    }
}

fn b64(s: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .map_err(|e| e.to_string())
}

fn key_bytes(jwk: &Value, field: &str) -> Result<Vec<u8>, String> {
    b64(jwk[field]
        .as_str()
        .ok_or_else(|| format!("JWK is missing `{field}`"))?)
}

/// Verifies `token` against the JWKS of its issuer in `trusted`.
pub fn verify(trusted: &Jwks, token: &str, now: i64) -> Result<Value, String> {
    let mut parts = token.splitn(3, '.');
    let (Some(h), Some(p), Some(sig)) = (parts.next(), parts.next(), parts.next()) else {
        return Err("token is not a JWT".into());
    };
    let header: Value = serde_json::from_slice(&b64(h)?).map_err(|e| e.to_string())?;
    let claims: Value = serde_json::from_slice(&b64(p)?).map_err(|e| e.to_string())?;
    let iss = claims["iss"].as_str().unwrap_or_default();
    let jwks = trusted
        .get(iss)
        .ok_or_else(|| format!("issuer `{iss}` is not trusted"))?;
    let kid = header["kid"].as_str();
    let alg = header["alg"].as_str().unwrap_or_default();
    let key = jwks["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|k| kid.is_none() || k["kid"].as_str() == kid)
        .ok_or_else(|| format!("no key `{}` for issuer `{iss}`", kid.unwrap_or("")))?;
    let msg = &token.as_bytes()[..h.len() + 1 + p.len()];
    let sig = b64(sig)?;
    let ok = match alg {
        "RS256" => RsaPublicKeyComponents {
            n: key_bytes(key, "n")?,
            e: key_bytes(key, "e")?,
        }
        .verify(&signature::RSA_PKCS1_2048_8192_SHA256, msg, &sig)
        .is_ok(),
        "ES256" => {
            let mut point = vec![4u8];
            point.extend(key_bytes(key, "x")?);
            point.extend(key_bytes(key, "y")?);
            UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
                .verify(msg, &sig)
                .is_ok()
        }
        other => return Err(format!("unsupported alg `{other}`")),
    };
    if !ok {
        return Err("signature verification failed".into());
    }
    if claims["exp"].as_i64().is_some_and(|exp| exp < now) {
        return Err("token is expired".into());
    }
    Ok(claims)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    use serde_json::json;

    fn signed(claims: &Value) -> (String, Jwks) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let enc = |v: &[u8]| URL_SAFE_NO_PAD.encode(v);
        let input = format!(
            "{}.{}",
            enc(br#"{"alg":"ES256","kid":"k1"}"#),
            enc(claims.to_string().as_bytes())
        );
        let sig = kp.sign(&rng, input.as_bytes()).unwrap();
        let pt = kp.public_key().as_ref();
        let jwk = json!({"kty": "EC", "crv": "P-256", "kid": "k1", "x": enc(&pt[1..33]), "y": enc(&pt[33..])});
        let mut trusted = Map::new();
        trusted.insert("https://ci".into(), json!({"keys": [jwk]}));
        (format!("{input}.{}", enc(sig.as_ref())), trusted)
    }

    #[test]
    fn verifies_signature_issuer_and_expiry() {
        let (tok, trusted) = signed(&json!({"iss": "https://ci", "sub": "repo:o/r", "exp": 100}));
        assert_eq!(verify(&trusted, &tok, 50).unwrap()["sub"], "repo:o/r");
        assert_eq!(verify(&trusted, &tok, 200).unwrap_err(), "token is expired");

        let mut tampered = tok.clone();
        tampered.replace_range(tok.len() - 4.., "AAAA");
        assert!(verify(&trusted, &tampered, 50).is_err());

        let (other, _) = signed(&json!({"iss": "https://elsewhere"}));
        assert!(verify(&trusted, &other, 50)
            .unwrap_err()
            .contains("not trusted"));
    }
}
