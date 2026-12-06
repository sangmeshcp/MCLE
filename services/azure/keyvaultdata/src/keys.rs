use base64::Engine as _;
use mcle_engine_kms::{
    der_to_fixed, fixed_to_der, Hash, KeySpec, KmsEngine, KmsError, Message, Padding, SignAlg,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, SandboxId};
use serde_json::{json, Value};

fn bad(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("BadParameter")
}

fn forbidden(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::AccessDenied, msg).with_code("Forbidden")
}

pub fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn unb64(v: &Value, field: &str) -> Result<Vec<u8>, CloudError> {
    let s = v[field]
        .as_str()
        .ok_or_else(|| bad(format!("The parameter '{field}' is required.")))?;
    let s = s.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(s))
        .map_err(|_| bad(format!("The parameter '{field}' is not valid base64url.")))
}

pub fn engine_error(e: KmsError) -> CloudError {
    match e {
        KmsError::Unsupported(m) => bad(format!("{m} is not supported by this emulator.")),
        KmsError::InvalidInput(m) => bad(m),
        KmsError::NotEnabled(_) => forbidden("Operation is not allowed on a disabled key."),
        KmsError::InvalidCiphertext => bad("The ciphertext could not be decrypted."),
        KmsError::WrongKeyType => bad("The algorithm is not valid for this key type."),
        KmsError::NoSuchKey | KmsError::NoSuchVersion => {
            CloudError::not_found("The key's material was not found.").with_code("KeyNotFound")
        }
        other => CloudError::internal(format!("{other:?}")),
    }
}

fn is_ec(kty: &str) -> bool {
    kty.starts_with("EC")
}

/// The engine spec for a key type, size and curve.
pub fn spec(kty: &str, size: Option<u64>, crv: Option<&str>) -> Result<KeySpec, CloudError> {
    match kty {
        "RSA" | "RSA-HSM" => {
            let bits = size.unwrap_or(2048);
            if ![2048, 3072, 4096].contains(&bits) {
                return Err(bad(format!("Invalid key size {bits}.")));
            }
            Ok(KeySpec::Rsa(bits as u32))
        }
        "EC" | "EC-HSM" => match crv.unwrap_or("P-256") {
            "P-256" => Ok(KeySpec::EcP256),
            "P-384" => Ok(KeySpec::EcP384),
            other => Err(bad(format!(
                "The curve '{other}' is not supported by this emulator."
            ))),
        },
        other => Err(bad(format!("The key type '{other}' is not supported."))),
    }
}

/// The spec of an existing version, from its public JWK.
pub fn spec_of(jwk: &Value) -> Result<KeySpec, CloudError> {
    let kty = jwk["kty"].as_str().unwrap_or("RSA");
    let size = if is_ec(kty) {
        None
    } else {
        Some(unb64(jwk, "n")?.len() as u64 * 8)
    };
    spec(kty, size, jwk["crv"].as_str())
}

pub fn default_ops(kty: &str) -> Value {
    if is_ec(kty) {
        json!(["sign", "verify"])
    } else {
        json!([
            "encrypt",
            "decrypt",
            "sign",
            "verify",
            "wrapKey",
            "unwrapKey"
        ])
    }
}

/// The private key in an imported JWK, as the engine's PKCS#8 material.
pub fn import_material(jwk: &Value) -> Result<(KeySpec, Vec<u8>), CloudError> {
    let kty = jwk["kty"].as_str().unwrap_or_default();
    let missing = || bad("The JSON Web Key must include its private key.");
    if jwk["d"].is_null() {
        return Err(missing());
    }
    let der = if is_ec(kty) {
        if jwk["crv"].as_str() != Some("P-256") {
            return Err(bad(
                "Importing keys on curves other than P-256 is not supported by this emulator.",
            ));
        }
        use p256::pkcs8::EncodePrivateKey as _;
        p256::SecretKey::from_slice(&unb64(jwk, "d")?)
            .map_err(|_| bad("The EC private key is invalid."))?
            .to_pkcs8_der()
            .map_err(|_| bad("The EC private key is invalid."))?
            .as_bytes()
            .to_vec()
    } else {
        use rsa::pkcs8::EncodePrivateKey as _;
        use rsa::BoxedUint;
        let bits = unb64(jwk, "n")?.len() as u32 * 8;
        let int = |f: &str| {
            BoxedUint::from_be_slice(&unb64(jwk, f)?, bits)
                .map_err(|_| bad(format!("The RSA parameter '{f}' is invalid.")))
        };
        let primes = if jwk["p"].is_null() {
            vec![]
        } else {
            vec![int("p")?, int("q")?]
        };
        let key = rsa::PrivateKey::from_components(int("n")?, int("e")?, int("d")?, primes)
            .map_err(|e| bad(format!("The RSA private key is invalid: {e}")))?;
        key.to_pkcs8_der()
            .map_err(|e| bad(format!("The RSA private key is invalid: {e}")))?
            .as_bytes()
            .to_vec()
    };
    let size = if is_ec(kty) {
        None
    } else {
        Some(unb64(jwk, "n")?.len() as u64 * 8)
    };
    Ok((spec(kty, size, jwk["crv"].as_str())?, der))
}

fn padding(alg: &str) -> Result<Padding, CloudError> {
    match alg {
        "RSA-OAEP" => Ok(Padding::Oaep(Hash::Sha1)),
        "RSA-OAEP-256" => Ok(Padding::Oaep(Hash::Sha256)),
        "RSA1_5" => Ok(Padding::Pkcs1),
        other => Err(bad(format!(
            "The algorithm '{other}' is not supported by this emulator."
        ))),
    }
}

fn sign_alg(alg: &str) -> Result<(SignAlg, usize), CloudError> {
    Ok(match alg {
        "RS256" => (SignAlg::RsaPkcs1(Hash::Sha256), 0),
        "RS384" => (SignAlg::RsaPkcs1(Hash::Sha384), 0),
        "RS512" => (SignAlg::RsaPkcs1(Hash::Sha512), 0),
        "PS256" => (SignAlg::RsaPss(Hash::Sha256), 0),
        "PS384" => (SignAlg::RsaPss(Hash::Sha384), 0),
        "PS512" => (SignAlg::RsaPss(Hash::Sha512), 0),
        "ES256" => (SignAlg::Ecdsa(Hash::Sha256), 32),
        "ES384" => (SignAlg::Ecdsa(Hash::Sha384), 48),
        other => {
            return Err(bad(format!(
                "The algorithm '{other}' is not supported by this emulator."
            )))
        }
    })
}

/// A cryptographic operation on one key version (`material` is its engine key).
pub fn operate(
    keys: &KmsEngine,
    sb: &SandboxId,
    op: &str,
    material: &str,
    version: &Value,
    kid: &str,
    b: &Value,
) -> Result<Value, CloudError> {
    if version["attributes"]["enabled"] == json!(false) {
        return Err(forbidden(format!(
            "Operation {op} is not allowed on a disabled key."
        )));
    }
    let permitted = version["key"]["key_ops"]
        .as_array()
        .is_none_or(|ops| ops.iter().any(|o| o == op));
    if !permitted {
        return Err(forbidden(format!(
            "Operation {op} is not permitted on this key."
        )));
    }
    let alg = b["alg"]
        .as_str()
        .ok_or_else(|| bad("The parameter 'alg' is required."))?;
    let kty = version["key"]["kty"].as_str().unwrap_or_default();
    let out = match op {
        "encrypt" | "wrapKey" | "decrypt" | "unwrapKey" => {
            if is_ec(kty) {
                return Err(bad(format!("Operation {op} is not supported for EC keys.")));
            }
            let p = padding(alg)?;
            let data = unb64(b, "value")?;
            let r = if matches!(op, "encrypt" | "wrapKey") {
                keys.rsa_encrypt(sb, material, None, p, &data)
            } else {
                keys.rsa_decrypt(sb, material, None, p, &data)
            };
            r.map_err(|e| match e {
                KmsError::InvalidCiphertext | KmsError::InvalidInput(_) => {
                    bad("The ciphertext could not be decrypted with this key.")
                }
                e => engine_error(e),
            })?
        }
        "sign" => {
            let (alg, size) = sign_alg(alg)?;
            let digest = unb64(b, "value")?;
            let sig = keys
                .sign(sb, material, None, alg, Message::Digest(&digest))
                .map_err(engine_error)?;
            if size > 0 {
                der_to_fixed(&sig, size).ok_or_else(|| CloudError::internal("bad signature"))?
            } else {
                sig
            }
        }
        "verify" => {
            let (alg, size) = sign_alg(alg)?;
            let digest = unb64(b, "digest")?;
            let mut sig = unb64(b, "value")?;
            if size > 0 {
                if sig.len() != 2 * size {
                    return Ok(json!({"value": false}));
                }
                sig = fixed_to_der(&sig);
            }
            let ok = keys
                .verify(sb, material, None, alg, Message::Digest(&digest), &sig)
                .map_err(engine_error)?;
            return Ok(json!({"value": ok}));
        }
        _ => return Err(CloudError::not_implemented("keyvaultdata", op)),
    };
    Ok(json!({"kid": kid, "value": b64(&out)}))
}
