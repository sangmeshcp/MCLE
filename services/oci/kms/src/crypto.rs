use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_cloud_oci::ocid::{conflict, invalid, not_found};
use mcle_engine_kms::{Hash, KeySpec, KmsEngine, KmsError, Message, Padding, SignAlg};
use mcle_sdk::{CloudError, SandboxId};
use serde_json::{json, Value};

pub fn engine_error(e: KmsError, what: &str) -> CloudError {
    match e {
        KmsError::NotEnabled(_) => conflict(format!("The {what} is not enabled.")),
        KmsError::InvalidCiphertext => invalid("The ciphertext is invalid for this key."),
        KmsError::Unsupported(m) => invalid(format!("{m} is not supported by this emulator.")),
        KmsError::InvalidInput(m) => invalid(m),
        KmsError::WrongKeyType => invalid(format!("The {what} does not support this operation.")),
        KmsError::NoSuchKey | KmsError::NoSuchVersion => not_found("Key", what),
        other => CloudError::internal(format!("{other:?}")),
    }
}

/// The engine spec for a `KeyShape`.
pub fn spec(shape: &Value) -> Result<KeySpec, CloudError> {
    let len = shape["length"].as_u64().unwrap_or(0);
    match (shape["algorithm"].as_str(), len) {
        (Some("AES"), 32) => Ok(KeySpec::Symmetric),
        (Some("RSA"), 256 | 384 | 512) => Ok(KeySpec::Rsa(len as u32 * 8)),
        (Some("ECDSA"), _) => match (shape["curveId"].as_str(), len) {
            (Some("NIST_P256") | None, 32) => Ok(KeySpec::EcP256),
            (Some("NIST_P384") | None, 48) => Ok(KeySpec::EcP384),
            _ => Err(invalid(
                "Only NIST_P256 and NIST_P384 ECDSA keys are supported by this emulator.",
            )),
        },
        (Some("AES"), _) => Err(invalid(
            "Only 32-byte AES keys are supported by this emulator.",
        )),
        _ => Err(invalid("The key shape is invalid.")),
    }
}

pub fn decode(v: &Value, field: &str) -> Result<Vec<u8>, CloudError> {
    let s = v[field]
        .as_str()
        .ok_or_else(|| invalid(format!("{field} is required.")))?;
    B64.decode(s)
        .map_err(|_| invalid(format!("{field} must be base64-encoded.")))
}

/// `associatedData` as additional authenticated data: its pairs sorted by key, as JSON.
fn aad(v: &Value) -> Vec<u8> {
    match v["associatedData"].as_object() {
        None => Vec::new(),
        Some(m) => {
            let mut pairs: Vec<_> = m.iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            serde_json::to_vec(&pairs).unwrap_or_default()
        }
    }
}

fn crc32(data: &[u8]) -> String {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    (!crc).to_string()
}

fn sign_alg(name: &str) -> Result<SignAlg, CloudError> {
    let hash = |h: &str| match h {
        "256" => Ok(Hash::Sha256),
        "384" => Ok(Hash::Sha384),
        "512" => Ok(Hash::Sha512),
        _ => Err(invalid(format!(
            "The signing algorithm {name} is not supported by this emulator."
        ))),
    };
    let parts: Vec<&str> = name.split('_').collect();
    match parts.as_slice() {
        ["SHA", h, "RSA", "PKCS", "PSS"] => Ok(SignAlg::RsaPss(hash(h)?)),
        ["SHA", h, "RSA", "PKCS1", "V1", "5"] => Ok(SignAlg::RsaPkcs1(hash(h)?)),
        ["ECDSA", "SHA", h] => Ok(SignAlg::Ecdsa(hash(h)?)),
        _ => Err(invalid(format!(
            "The signing algorithm {name} is not supported by this emulator."
        ))),
    }
}

/// The engine version id for a key version OCID (the primary when none is named).
pub fn engine_version(
    keys: &KmsEngine,
    sb: &SandboxId,
    material: &str,
    version: Option<&str>,
) -> Result<Option<String>, CloudError> {
    let Some(ocid) = version else {
        return Ok(None);
    };
    let k = keys
        .get(sb, material)
        .ok_or_else(|| not_found("Key", material))?;
    k.versions
        .iter()
        .find(|v| v.meta["ocid"] == ocid)
        .map(|v| Some(v.id.clone()))
        .ok_or_else(|| not_found("KeyVersion", ocid))
}

/// A crypto-endpoint operation on a key (`material` is its engine key).
pub fn operate(
    keys: &KmsEngine,
    sb: &SandboxId,
    op: &str,
    material: &str,
    b: &Value,
) -> Result<Value, CloudError> {
    let key_id = b["keyId"].clone();
    let k = keys
        .get(sb, material)
        .ok_or_else(|| not_found("Key", key_id.as_str().unwrap_or_default()))?;
    let version = engine_version(keys, sb, material, b["keyVersionId"].as_str())?;
    let fail = |e| engine_error(e, "key version");
    let ocid_of = |id: &str| {
        k.version(id)
            .map(|v| v.meta["ocid"].clone())
            .unwrap_or(Value::Null)
    };
    Ok(match op {
        "Encrypt" => {
            let pt = decode(b, "plaintext")?;
            let alg = b["encryptionAlgorithm"].as_str().unwrap_or("AES_256_GCM");
            let id = version.clone().unwrap_or_else(|| k.primary.clone());
            let ct = match alg {
                "AES_256_GCM" => keys.encrypt(sb, material, Some(&id), &pt, &aad(b)),
                "RSA_OAEP_SHA_1" => {
                    keys.rsa_encrypt(sb, material, Some(&id), Padding::Oaep(Hash::Sha1), &pt)
                }
                "RSA_OAEP_SHA_256" => {
                    keys.rsa_encrypt(sb, material, Some(&id), Padding::Oaep(Hash::Sha256), &pt)
                }
                other => {
                    return Err(invalid(format!(
                        "The encryption algorithm {other} is not supported."
                    )))
                }
            }
            .map_err(fail)?;
            json!({
                "ciphertext": B64.encode(ct),
                "keyId": key_id,
                "keyVersionId": ocid_of(&id),
                "encryptionAlgorithm": alg,
            })
        }
        "Decrypt" => {
            let ct = decode(b, "ciphertext")?;
            let alg = b["encryptionAlgorithm"].as_str().unwrap_or("AES_256_GCM");
            let (pt, id) = match alg {
                "AES_256_GCM" => {
                    let owner = KmsEngine::ciphertext_key(&ct)
                        .filter(|(m, _, _)| m == material)
                        .ok_or_else(|| invalid("The ciphertext is invalid for this key."))?;
                    let d = keys.decrypt(sb, &ct, &aad(b)).map_err(fail)?;
                    (d.plaintext, owner.1)
                }
                "RSA_OAEP_SHA_1" | "RSA_OAEP_SHA_256" => {
                    let h = if alg.ends_with('1') {
                        Hash::Sha1
                    } else {
                        Hash::Sha256
                    };
                    let id = version.clone().unwrap_or_else(|| k.primary.clone());
                    let pt = keys
                        .rsa_decrypt(sb, material, Some(&id), Padding::Oaep(h), &ct)
                        .map_err(|e| match e {
                            KmsError::NotEnabled(_) => fail(e),
                            _ => invalid("The ciphertext is invalid for this key."),
                        })?;
                    (pt, id)
                }
                other => {
                    return Err(invalid(format!(
                        "The encryption algorithm {other} is not supported."
                    )))
                }
            };
            json!({
                "plaintext": B64.encode(&pt),
                "plaintextChecksum": crc32(&pt),
                "keyId": key_id,
                "keyVersionId": ocid_of(&id),
                "encryptionAlgorithm": alg,
            })
        }
        "GenerateDataEncryptionKey" => {
            let len = b["keyShape"]["length"].as_u64().unwrap_or(32);
            if b["keyShape"]["algorithm"].as_str() != Some("AES") || ![16, 24, 32].contains(&len) {
                return Err(invalid(
                    "The data key shape must be AES with length 16, 24 or 32.",
                ));
            }
            let pt = keys.random(len as usize).map_err(fail)?;
            let ct = keys
                .encrypt(sb, material, None, &pt, &aad(b))
                .map_err(fail)?;
            let mut out = json!({"ciphertext": B64.encode(ct)});
            if b["includePlaintextKey"] == json!(true) {
                out["plaintext"] = json!(B64.encode(&pt));
                out["plaintextChecksum"] = json!(crc32(&pt));
            }
            out
        }
        "Sign" | "Verify" => {
            let name = b["signingAlgorithm"]
                .as_str()
                .ok_or_else(|| invalid("signingAlgorithm is required."))?;
            let alg = sign_alg(name)?;
            let data = decode(b, "message")?;
            let msg = if b["messageType"].as_str() == Some("DIGEST") {
                Message::Digest(&data)
            } else {
                Message::Raw(&data)
            };
            let id = version.clone().unwrap_or_else(|| k.primary.clone());
            if op == "Sign" {
                let sig = keys.sign(sb, material, Some(&id), alg, msg).map_err(fail)?;
                json!({
                    "keyId": key_id,
                    "keyVersionId": ocid_of(&id),
                    "signature": B64.encode(sig),
                    "signingAlgorithm": name,
                })
            } else {
                let sig = decode(b, "signature")?;
                let ok = keys
                    .verify(sb, material, Some(&id), alg, msg, &sig)
                    .map_err(fail)?;
                json!({"isSignatureValid": ok})
            }
        }
        _ => return Err(CloudError::not_implemented("kms", op)),
    })
}
