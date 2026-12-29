//! RS256 JWT signing with RSA-2048 keys generated on first use and held only in memory.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{self, RsaKeyPair, RsaPublicKeyComponents};
use rsa::pkcs8::EncodePrivateKey;
use rsa::traits::PublicKeyParts;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub struct RsaSigner {
    key: RsaKeyPair,
    kid: String,
    n: Vec<u8>,
    e: Vec<u8>,
}

struct SystemRng;

#[derive(Debug)]
struct RngFailed;

impl std::fmt::Display for RngFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("system RNG failed")
    }
}

impl std::error::Error for RngFailed {}

impl rsa::rand_core::TryRng for SystemRng {
    type Error = RngFailed;
    fn try_next_u32(&mut self) -> Result<u32, RngFailed> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn try_next_u64(&mut self) -> Result<u64, RngFailed> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), RngFailed> {
        SystemRandom::new().fill(dst).map_err(|_| RngFailed)
    }
}

impl rsa::rand_core::TryCryptoRng for SystemRng {}

pub(crate) fn new_rsa(bits: usize) -> Option<rsa::PrivateKey> {
    rsa::PrivateKey::new(&mut SystemRng, bits).ok()
}

impl RsaSigner {
    /// A fresh 2048-bit key. `None` only if the system RNG fails.
    pub fn generate(kid: &str) -> Option<Self> {
        let private = new_rsa(2048)?;
        let der = private.to_pkcs8_der().ok()?;
        Some(Self {
            key: RsaKeyPair::from_pkcs8(der.as_bytes()).ok()?,
            kid: kid.to_string(),
            n: private.n_bytes().to_vec(),
            e: private.e_bytes().to_vec(),
        })
    }

    pub fn kid(&self) -> &str {
        &self.kid
    }

    pub fn sign(&self, claims: &Value) -> String {
        let header = json!({"alg": "RS256", "typ": "JWT", "kid": self.kid});
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let mut sig = vec![0u8; self.key.public().modulus_len()];
        let signed = self.key.sign(
            &signature::RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            input.as_bytes(),
            &mut sig,
        );
        if signed.is_err() {
            sig.clear();
        }
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
    }

    /// The claims of a token this key signed. Only the signature, `alg` and `kid` are
    /// checked; expiry, issuer and audience are the caller's.
    pub fn verify(&self, token: &str) -> Option<Value> {
        let mut parts = token.split('.');
        let (h, p, s) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(h).ok()?).ok()?;
        if header["alg"] != "RS256" || header["kid"] != self.kid.as_str() {
            return None;
        }
        RsaPublicKeyComponents {
            n: &self.n,
            e: &self.e,
        }
        .verify(
            &signature::RSA_PKCS1_2048_8192_SHA256,
            &token.as_bytes()[..h.len() + 1 + p.len()],
            &URL_SAFE_NO_PAD.decode(s).ok()?,
        )
        .ok()?;
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p).ok()?).ok()
    }

    /// `false` only for a token that names this key and that it did not sign.
    pub fn accepts(&self, token: &str) -> bool {
        crate::verify::jwt_kid(token).as_deref() != Some(&self.kid) || self.verify(token).is_some()
    }

    /// The public key as a JWK.
    pub fn jwk(&self) -> Value {
        json!({
            "kty": "RSA",
            "alg": "RS256",
            "use": "sig",
            "kid": self.kid,
            "n": URL_SAFE_NO_PAD.encode(&self.n),
            "e": URL_SAFE_NO_PAD.encode(&self.e),
        })
    }

    /// `{"keys": [...]}` with this key only.
    pub fn jwks(&self) -> Value {
        json!({"keys": [self.jwk()]})
    }
}

/// The process-wide key named `name`, generated the first time it is asked for. The name must
/// include whatever separates issuers that may not accept each other's tokens.
pub fn shared_signer(name: &str) -> Option<Arc<RsaSigner>> {
    type Slot = Arc<OnceLock<Option<Arc<RsaSigner>>>>;
    static KEYS: OnceLock<Mutex<HashMap<String, Slot>>> = OnceLock::new();
    let slot = {
        let mut keys = match KEYS.get_or_init(Default::default).lock() {
            Ok(k) => k,
            Err(p) => p.into_inner(),
        };
        keys.entry(name.to_string()).or_default().clone()
    };
    // Generation is slow; the map lock is not held for it.
    slot.get_or_init(|| {
        let mut kid = [0u8; 16];
        SystemRandom::new().fill(&mut kid).ok()?;
        RsaSigner::generate(&URL_SAFE_NO_PAD.encode(kid)).map(Arc::new)
    })
    .clone()
}

/// Whether the key `(n, e)` signed the RS256 `token`.
pub fn verify_rs256(token: &str, n: &[u8], e: &[u8]) -> bool {
    let Some((input, sig)) = token.rsplit_once('.') else {
        return false;
    };
    URL_SAFE_NO_PAD
        .decode(sig.trim_end_matches('='))
        .is_ok_and(|sig| {
            RsaPublicKeyComponents { n, e }
                .verify(
                    &signature::RSA_PKCS1_2048_8192_SHA256,
                    input.as_bytes(),
                    &sig,
                )
                .is_ok()
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn signs_and_verifies_rs256_only() {
        let s = shared_signer("test-a").unwrap();
        assert_eq!(s.kid(), shared_signer("test-a").unwrap().kid());
        let tok = s.sign(&json!({"sub": "a"}));
        assert_eq!(s.verify(&tok).unwrap()["sub"], "a");

        let other = shared_signer("test-b").unwrap();
        assert!(other.verify(&tok).is_none());

        let payload = tok.split('.').nth(1).unwrap();
        for header in [
            json!({"alg": "none", "kid": s.kid()}),
            json!({"alg": "HS256", "kid": s.kid()}),
        ] {
            let h = URL_SAFE_NO_PAD.encode(header.to_string());
            let sig = tok.rsplit('.').next().unwrap();
            assert!(s.verify(&format!("{h}.{payload}.{sig}")).is_none());
            assert!(s.verify(&format!("{h}.{payload}.")).is_none());
        }
        assert!(s.verify(&format!("{tok}.x")).is_none());
    }
}
