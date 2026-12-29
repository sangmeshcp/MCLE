//! ES256 JWT signing with a key generated per process, for clients that refuse `alg: none`.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{
    EcdsaKeyPair, KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED,
    ECDSA_P256_SHA256_FIXED_SIGNING,
};
use serde_json::{json, Value};

pub struct JwtSigner {
    key: EcdsaKeyPair,
    kid: String,
    rng: SystemRandom,
}

impl JwtSigner {
    /// A fresh P-256 key. `None` only if the system RNG fails.
    pub fn generate(kid: &str) -> Option<Self> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).ok()?;
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .ok()?;
        Some(Self {
            key,
            kid: kid.to_string(),
            rng,
        })
    }

    pub fn sign(&self, claims: &Value) -> String {
        let header = json!({"alg": "ES256", "typ": "JWT", "kid": self.kid});
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let sig = self
            .key
            .sign(&self.rng, input.as_bytes())
            .map(|s| URL_SAFE_NO_PAD.encode(s.as_ref()))
            .unwrap_or_default();
        format!("{input}.{sig}")
    }

    /// `false` only for a token that names this key and that it did not sign.
    pub fn accepts(&self, token: &str) -> bool {
        if crate::verify::jwt_kid(token).as_deref() != Some(&self.kid) {
            return true;
        }
        let Some((input, sig)) = token.rsplit_once('.') else {
            return false;
        };
        URL_SAFE_NO_PAD.decode(sig).is_ok_and(|sig| {
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, self.key.public_key().as_ref())
                .verify(input.as_bytes(), &sig)
                .is_ok()
        })
    }

    /// The public key as a JWK (`kty: EC`, `crv: P-256`).
    pub fn jwk(&self) -> Value {
        let point = self.key.public_key().as_ref();
        json!({
            "kty": "EC",
            "crv": "P-256",
            "alg": "ES256",
            "use": "sig",
            "kid": self.kid,
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&point[33..65]),
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn signs_verifiable_es256() {
        let s = JwtSigner::generate("k1").unwrap();
        let tok = s.sign(&json!({"sub": "a"}));
        let (input, sig) = tok.rsplit_once('.').unwrap();
        assert_eq!(crate::jwt_claims(&tok).unwrap()["sub"], "a");
        let jwk = s.jwk();
        let mut point = vec![4u8];
        for c in ["x", "y"] {
            point.extend(URL_SAFE_NO_PAD.decode(jwk[c].as_str().unwrap()).unwrap());
        }
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
            .verify(input.as_bytes(), &URL_SAFE_NO_PAD.decode(sig).unwrap())
            .unwrap();
        assert!(s.accepts(&tok));
        assert!(!s.accepts(&format!("{input}.{}", URL_SAFE_NO_PAD.encode([0u8; 64]))));
        assert!(JwtSigner::generate("k2").unwrap().accepts(&tok));
    }
}
