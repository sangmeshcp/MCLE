//! Encrypt, decrypt, data keys, signatures and MACs.

use crate::{blob, context, engine_error, err, invalid_usage, unsupported, validation, Kms};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_engine_kms::{Hash, KeySpec, KmsEngine, KmsError, Message, Padding, SignAlg};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudRecord, Host, OpInput, RequestContext, SandboxId};
use serde_json::{json, Value};

const MAX_PLAINTEXT: usize = 4096;

pub fn key_spec(name: &str) -> Result<KeySpec, CloudError> {
    Ok(match name {
        "SYMMETRIC_DEFAULT" => KeySpec::Symmetric,
        "RSA_2048" => KeySpec::Rsa(2048),
        "RSA_3072" => KeySpec::Rsa(3072),
        "RSA_4096" => KeySpec::Rsa(4096),
        "ECC_NIST_P256" => KeySpec::EcP256,
        "ECC_NIST_P384" => KeySpec::EcP384,
        "HMAC_256" => KeySpec::Hmac(256),
        "HMAC_384" => KeySpec::Hmac(384),
        "HMAC_512" => KeySpec::Hmac(512),
        other => {
            return Err(unsupported(format!(
                "KeySpec {other} is not supported by this emulator"
            )))
        }
    })
}

/// The metadata field that lists a key's algorithms, and the algorithms.
pub fn algorithms(spec: KeySpec, usage: &str) -> (&'static str, Vec<&'static str>) {
    match (spec, usage) {
        (KeySpec::Symmetric, _) => ("EncryptionAlgorithms", vec!["SYMMETRIC_DEFAULT"]),
        (KeySpec::Rsa(_), "ENCRYPT_DECRYPT") => (
            "EncryptionAlgorithms",
            vec!["RSAES_OAEP_SHA_1", "RSAES_OAEP_SHA_256"],
        ),
        (KeySpec::Rsa(_), _) => (
            "SigningAlgorithms",
            vec![
                "RSASSA_PSS_SHA_256",
                "RSASSA_PSS_SHA_384",
                "RSASSA_PSS_SHA_512",
                "RSASSA_PKCS1_V1_5_SHA_256",
                "RSASSA_PKCS1_V1_5_SHA_384",
                "RSASSA_PKCS1_V1_5_SHA_512",
            ],
        ),
        (KeySpec::EcP256, "KEY_AGREEMENT") => ("KeyAgreementAlgorithms", vec!["ECDH"]),
        (KeySpec::EcP256, _) => ("SigningAlgorithms", vec!["ECDSA_SHA_256"]),
        (KeySpec::EcP384, _) => ("SigningAlgorithms", vec!["ECDSA_SHA_384"]),
        (KeySpec::Hmac(bits), _) => (
            "MacAlgorithms",
            vec![match bits {
                384 => "HMAC_SHA_384",
                512 => "HMAC_SHA_512",
                _ => "HMAC_SHA_256",
            }],
        ),
    }
}

fn listed(rec: &CrudRecord, field: &str, alg: &str) -> Result<(), CloudError> {
    let ok = rec.body[field]
        .as_array()
        .is_some_and(|a| a.iter().any(|x| x == alg));
    if ok {
        Ok(())
    } else {
        Err(invalid_usage(format!(
            "Algorithm {alg} is incompatible with key spec {}.",
            rec.body["KeySpec"].as_str().unwrap_or_default()
        )))
    }
}

fn padding(alg: &str) -> Result<Padding, CloudError> {
    match alg {
        "RSAES_OAEP_SHA_1" => Ok(Padding::Oaep(Hash::Sha1)),
        "RSAES_OAEP_SHA_256" => Ok(Padding::Oaep(Hash::Sha256)),
        "RSAES_PKCS1_V1_5" => Ok(Padding::Pkcs1),
        other => Err(validation(format!("Unknown algorithm {other}"))),
    }
}

fn sign_alg(alg: &str) -> Result<SignAlg, CloudError> {
    let hash = |s: &str| match s {
        "256" => Ok(Hash::Sha256),
        "384" => Ok(Hash::Sha384),
        "512" => Ok(Hash::Sha512),
        _ => Err(validation(format!("Unknown signing algorithm {alg}"))),
    };
    let bits = alg.rsplit('_').next().unwrap_or_default();
    if alg.starts_with("RSASSA_PSS_SHA_") {
        Ok(SignAlg::RsaPss(hash(bits)?))
    } else if alg.starts_with("RSASSA_PKCS1_V1_5_SHA_") {
        Ok(SignAlg::RsaPkcs1(hash(bits)?))
    } else if alg.starts_with("ECDSA_SHA_") {
        Ok(SignAlg::Ecdsa(hash(bits)?))
    } else {
        Err(validation(format!("Unknown signing algorithm {alg}")))
    }
}

fn mac_hash(alg: &str) -> Result<Hash, CloudError> {
    match alg {
        "HMAC_SHA_256" => Ok(Hash::Sha256),
        "HMAC_SHA_384" => Ok(Hash::Sha384),
        "HMAC_SHA_512" => Ok(Hash::Sha512),
        other => Err(validation(format!("Unknown MAC algorithm {other}"))),
    }
}

fn plaintext(input: &OpInput, field: &str) -> Result<Vec<u8>, CloudError> {
    let p = blob(input, field)?;
    if p.is_empty() || p.len() > MAX_PLAINTEXT {
        return Err(validation(format!(
            "{field} must be between 1 and {MAX_PLAINTEXT} bytes"
        )));
    }
    Ok(p)
}

/// Encrypts `pt` under the key, returning the ciphertext and the algorithm used.
fn encrypt(
    kms: &Kms,
    ctx: &RequestContext,
    rec: &CrudRecord,
    alg: Option<&str>,
    pt: &[u8],
    aad: &[u8],
) -> Result<(Vec<u8>, String), CloudError> {
    kms.material_ok(ctx, rec)?;
    let alg = alg.unwrap_or("SYMMETRIC_DEFAULT");
    listed(rec, "EncryptionAlgorithms", alg)?;
    let key = Kms::engine_key(rec);
    let ct = if alg == "SYMMETRIC_DEFAULT" {
        kms.keys().encrypt(&ctx.sandbox, &key, None, pt, aad)
    } else {
        kms.keys()
            .rsa_encrypt(&ctx.sandbox, &key, None, padding(alg)?, pt)
    }
    .map_err(engine_error)?;
    Ok((ct, alg.to_string()))
}

/// Decrypts a ciphertext: symmetric ones name their key, asymmetric ones need `KeyId`.
fn decrypt(
    kms: &Kms,
    ctx: &RequestContext,
    key_id: Option<&str>,
    alg: Option<&str>,
    ct: &[u8],
    aad: &[u8],
) -> Result<(CrudRecord, Vec<u8>, String), CloudError> {
    let alg = alg.unwrap_or("SYMMETRIC_DEFAULT");
    if alg == "SYMMETRIC_DEFAULT" {
        let (key, _, _) = KmsEngine::ciphertext_key(ct).ok_or_else(invalid_ciphertext)?;
        let record_id = key.strip_prefix("aws/").ok_or_else(invalid_ciphertext)?;
        let id = record_id.rsplit('/').next().unwrap_or_default();
        let rec = kms.usable(ctx, id, "ENCRYPT_DECRYPT")?;
        if Kms::engine_key(&rec) != key {
            return Err(invalid_ciphertext());
        }
        if let Some(k) = key_id {
            if kms.find(ctx, k)?.id != rec.id {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "IncorrectKeyException",
                    "The key ID in the request does not identify the key used to encrypt the ciphertext.",
                ));
            }
        }
        let d = kms
            .keys()
            .decrypt(&ctx.sandbox, ct, aad)
            .map_err(|e| match e {
                KmsError::InvalidCiphertext => invalid_ciphertext(),
                e => engine_error(e),
            })?;
        return Ok((rec, d.plaintext, alg.to_string()));
    }
    let Some(k) = key_id else {
        return Err(validation(
            "KeyId is required to decrypt with an asymmetric key",
        ));
    };
    let rec = kms.usable(ctx, k, "ENCRYPT_DECRYPT")?;
    listed(&rec, "EncryptionAlgorithms", alg)?;
    let pt = kms
        .keys()
        .rsa_decrypt(
            &ctx.sandbox,
            &Kms::engine_key(&rec),
            None,
            padding(alg)?,
            ct,
        )
        .map_err(|_| invalid_ciphertext())?;
    Ok((rec, pt, alg.to_string()))
}

fn invalid_ciphertext() -> CloudError {
    err(ErrorKind::InvalidArgument, "InvalidCiphertextException", "")
}

fn data_key_len(input: &OpInput) -> Result<usize, CloudError> {
    match (
        input.body_str("KeySpec"),
        input.body["NumberOfBytes"].as_u64(),
    ) {
        (Some(_), Some(_)) => Err(validation(
            "Specify either KeySpec or NumberOfBytes, not both.",
        )),
        (Some("AES_256"), None) => Ok(32),
        (Some("AES_128"), None) => Ok(16),
        (Some(s), None) => Err(validation(format!("Unknown KeySpec {s}"))),
        (None, Some(n)) if (1..=1024).contains(&n) => Ok(n as usize),
        (None, Some(_)) => Err(validation("NumberOfBytes must be between 1 and 1024.")),
        (None, None) => Err(validation("Specify either KeySpec or NumberOfBytes.")),
    }
}

fn pair_spec(name: &str) -> Result<KeySpec, CloudError> {
    match key_spec(name)? {
        s @ (KeySpec::Rsa(_) | KeySpec::EcP256 | KeySpec::EcP384) => Ok(s),
        _ => Err(validation(format!("Unknown KeyPairSpec {name}"))),
    }
}

pub fn serve(
    kms: &Kms,
    ctx: &RequestContext,
    op: &str,
    input: &OpInput,
) -> Result<Value, CloudError> {
    let key_id = input.body_str("KeyId").unwrap_or_default();
    let aad = context(input, "EncryptionContext");
    match op {
        "Encrypt" => {
            let rec = kms.usable(ctx, key_id, "ENCRYPT_DECRYPT")?;
            let pt = plaintext(input, "Plaintext")?;
            let (ct, alg) = encrypt(
                kms,
                ctx,
                &rec,
                input.body_str("EncryptionAlgorithm"),
                &pt,
                &aad,
            )?;
            Ok(
                json!({"CiphertextBlob": B64.encode(ct), "KeyId": Kms::arn_of(&rec), "EncryptionAlgorithm": alg}),
            )
        }
        "Decrypt" => {
            let ct = blob(input, "CiphertextBlob")?;
            let (rec, pt, alg) = decrypt(
                kms,
                ctx,
                input.body_str("KeyId"),
                input.body_str("EncryptionAlgorithm"),
                &ct,
                &aad,
            )?;
            Ok(
                json!({"Plaintext": B64.encode(pt), "KeyId": Kms::arn_of(&rec), "EncryptionAlgorithm": alg}),
            )
        }
        "ReEncrypt" => {
            let ct = blob(input, "CiphertextBlob")?;
            let (src, pt, src_alg) = decrypt(
                kms,
                ctx,
                input.body_str("SourceKeyId"),
                input.body_str("SourceEncryptionAlgorithm"),
                &ct,
                &context(input, "SourceEncryptionContext"),
            )?;
            let dest_id = input
                .body_str("DestinationKeyId")
                .ok_or_else(|| validation("DestinationKeyId is required"))?;
            let dest = kms.usable(ctx, dest_id, "ENCRYPT_DECRYPT")?;
            let (ct, alg) = encrypt(
                kms,
                ctx,
                &dest,
                input.body_str("DestinationEncryptionAlgorithm"),
                &pt,
                &context(input, "DestinationEncryptionContext"),
            )?;
            Ok(json!({
                "CiphertextBlob": B64.encode(ct),
                "SourceKeyId": Kms::arn_of(&src),
                "KeyId": Kms::arn_of(&dest),
                "SourceEncryptionAlgorithm": src_alg,
                "DestinationEncryptionAlgorithm": alg,
            }))
        }
        "GenerateDataKey" | "GenerateDataKeyWithoutPlaintext" => {
            let rec = kms.usable(ctx, key_id, "ENCRYPT_DECRYPT")?;
            if rec.body["KeySpec"] != "SYMMETRIC_DEFAULT" {
                return Err(invalid_usage("Data keys need a symmetric key."));
            }
            let pt = kms
                .keys()
                .random(data_key_len(input)?)
                .map_err(engine_error)?;
            let (ct, _) = encrypt(kms, ctx, &rec, None, &pt, &aad)?;
            let mut out = json!({"CiphertextBlob": B64.encode(ct), "KeyId": Kms::arn_of(&rec)});
            if op == "GenerateDataKey" {
                out["Plaintext"] = json!(B64.encode(pt));
            }
            Ok(out)
        }
        "GenerateDataKeyPair" | "GenerateDataKeyPairWithoutPlaintext" => {
            let rec = kms.usable(ctx, key_id, "ENCRYPT_DECRYPT")?;
            if rec.body["KeySpec"] != "SYMMETRIC_DEFAULT" {
                return Err(invalid_usage("Data key pairs need a symmetric key."));
            }
            let spec_name = input
                .body_str("KeyPairSpec")
                .ok_or_else(|| validation("KeyPairSpec is required"))?;
            let (private, public) = kms
                .keys()
                .key_pair(pair_spec(spec_name)?)
                .map_err(engine_error)?;
            let (ct, _) = encrypt(kms, ctx, &rec, None, &private, &aad)?;
            let mut out = json!({
                "PrivateKeyCiphertextBlob": B64.encode(ct),
                "PublicKey": B64.encode(&public.der),
                "KeyId": Kms::arn_of(&rec),
                "KeyPairSpec": spec_name,
            });
            if op == "GenerateDataKeyPair" {
                out["PrivateKeyPlaintext"] = json!(B64.encode(private));
            }
            Ok(out)
        }
        "Sign" | "Verify" => {
            let rec = kms.usable(ctx, key_id, "SIGN_VERIFY")?;
            kms.material_ok(ctx, &rec)?;
            let alg_name = input
                .body_str("SigningAlgorithm")
                .ok_or_else(|| validation("SigningAlgorithm is required"))?;
            listed(&rec, "SigningAlgorithms", alg_name)?;
            let alg = sign_alg(alg_name)?;
            let message = blob(input, "Message")?;
            if message.is_empty() || message.len() > MAX_PLAINTEXT {
                return Err(validation("Message must be between 1 and 4096 bytes"));
            }
            let msg = match input.body_str("MessageType").unwrap_or("RAW") {
                "RAW" => Message::Raw(&message),
                "DIGEST" => Message::Digest(&message),
                other => return Err(validation(format!("Unknown MessageType {other}"))),
            };
            let key = Kms::engine_key(&rec);
            if op == "Sign" {
                let sig = kms
                    .keys()
                    .sign(&ctx.sandbox, &key, None, alg, msg)
                    .map_err(engine_error)?;
                return Ok(
                    json!({"KeyId": Kms::arn_of(&rec), "Signature": B64.encode(sig), "SigningAlgorithm": alg_name}),
                );
            }
            let sig = blob(input, "Signature")?;
            let ok = kms
                .keys()
                .verify(&ctx.sandbox, &key, None, alg, msg, &sig)
                .map_err(engine_error)?;
            if !ok {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "KMSInvalidSignatureException",
                    "",
                ));
            }
            Ok(
                json!({"KeyId": Kms::arn_of(&rec), "SignatureValid": true, "SigningAlgorithm": alg_name}),
            )
        }
        "GenerateMac" | "VerifyMac" => {
            let rec = kms.usable(ctx, key_id, "GENERATE_VERIFY_MAC")?;
            kms.material_ok(ctx, &rec)?;
            let alg_name = input
                .body_str("MacAlgorithm")
                .ok_or_else(|| validation("MacAlgorithm is required"))?;
            listed(&rec, "MacAlgorithms", alg_name)?;
            let message = blob(input, "Message")?;
            let mac = kms
                .keys()
                .mac(
                    &ctx.sandbox,
                    &Kms::engine_key(&rec),
                    None,
                    mac_hash(alg_name)?,
                    &message,
                )
                .map_err(engine_error)?;
            if op == "GenerateMac" {
                return Ok(
                    json!({"Mac": B64.encode(mac), "MacAlgorithm": alg_name, "KeyId": Kms::arn_of(&rec)}),
                );
            }
            if blob(input, "Mac")? != mac {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "KMSInvalidMacException",
                    "",
                ));
            }
            Ok(json!({"KeyId": Kms::arn_of(&rec), "MacValid": true, "MacAlgorithm": alg_name}))
        }
        "DeriveSharedSecret" => {
            let rec = kms.usable(ctx, key_id, "KEY_AGREEMENT")?;
            kms.material_ok(ctx, &rec)?;
            if input.body_str("KeyAgreementAlgorithm") != Some("ECDH") {
                return Err(validation("KeyAgreementAlgorithm must be ECDH"));
            }
            if !input.body["Recipient"].is_null() {
                return Err(unsupported("This emulator does not support Recipient"));
            }
            let peer = blob(input, "PublicKey")?;
            let secret = kms
                .keys()
                .shared_secret(&ctx.sandbox, &Kms::engine_key(&rec), &peer)
                .map_err(engine_error)?;
            if input.body["DryRun"] == true {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "DryRunOperationException",
                    "The request would have succeeded, but DryRun is set.",
                ));
            }
            Ok(json!({
                "KeyId": Kms::arn_of(&rec),
                "SharedSecret": B64.encode(secret),
                "KeyAgreementAlgorithm": "ECDH",
                "KeyOrigin": rec.body["Origin"],
            }))
        }
        "GetPublicKey" => {
            let rec = kms.find(ctx, key_id)?;
            let spec = key_spec(rec.body["KeySpec"].as_str().unwrap_or_default())?;
            if !spec.is_asymmetric() {
                return Err(unsupported(format!(
                    "{} is not an asymmetric key",
                    Kms::arn_of(&rec)
                )));
            }
            let pk = kms
                .keys()
                .public_key(&ctx.sandbox, &Kms::engine_key(&rec), None)
                .map_err(engine_error)?;
            let mut out = json!({
                "KeyId": Kms::arn_of(&rec),
                "PublicKey": B64.encode(&pk.der),
                "KeySpec": rec.body["KeySpec"],
                "CustomerMasterKeySpec": rec.body["KeySpec"],
                "KeyUsage": rec.body["KeyUsage"],
            });
            for f in [
                "EncryptionAlgorithms",
                "SigningAlgorithms",
                "KeyAgreementAlgorithms",
            ] {
                if !rec.body[f].is_null() {
                    out[f] = rec.body[f].clone();
                }
            }
            Ok(out)
        }
        other => Err(CloudError::not_implemented("kms", other)),
    }
}

/// A one-time RSA wrapping key for importing key material, stored as an engine key named by
/// the import token.
pub fn wrapping_key(
    keys: &KmsEngine,
    host: &Host,
    sb: &SandboxId,
    input: &OpInput,
) -> Result<(String, Vec<u8>), CloudError> {
    let alg = input.body_str("WrappingAlgorithm").unwrap_or_default();
    padding(alg).map_err(|_| {
        unsupported(format!(
            "WrappingAlgorithm {alg} is not supported by this emulator"
        ))
    })?;
    let bits = match input.body_str("WrappingKeySpec").unwrap_or("RSA_2048") {
        "RSA_2048" => 2048,
        "RSA_3072" => 3072,
        "RSA_4096" => 4096,
        other => return Err(validation(format!("Unknown WrappingKeySpec {other}"))),
    };
    let token = format!("aws-import/{}", host.ids.uuid());
    keys.create(sb, &token, KeySpec::Rsa(bits), None)
        .map_err(engine_error)?;
    let pk = keys.public_key(sb, &token, None).map_err(engine_error)?;
    Ok((token, pk.der))
}

pub fn unwrap_material(
    keys: &KmsEngine,
    sb: &SandboxId,
    token: &str,
    alg: &str,
    wrapped: &[u8],
) -> Result<Vec<u8>, CloudError> {
    keys.rsa_decrypt(sb, token, None, padding(alg)?, wrapped)
        .map_err(|_| {
            err(
                ErrorKind::InvalidArgument,
                "IncorrectKeyMaterialException",
                "The key material could not be unwrapped with the import token's wrapping key",
            )
        })
}
