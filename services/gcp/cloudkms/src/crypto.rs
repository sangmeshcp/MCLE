use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_cloud_gcp::hash::crc32c;
use mcle_engine_kms::{Hash, KeySpec, KmsError, VersionState};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::CloudError;
use serde_json::{json, Value};

pub fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

pub fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", msg)
}

pub fn precondition(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "FAILED_PRECONDITION", msg)
}

pub fn not_found(name: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "NOT_FOUND",
        format!("{name} not found."),
    )
}

pub fn engine_error(e: KmsError, name: &str) -> CloudError {
    match e {
        KmsError::NotEnabled(s) => precondition(format!(
            "{name} is not enabled, current state is: {}.",
            state_name(s)
        )),
        KmsError::NoSuchKey | KmsError::NoSuchVersion => not_found(name),
        KmsError::InvalidCiphertext => invalid("Decryption failed: the ciphertext is invalid."),
        KmsError::Unsupported(m) => invalid(format!("{m} is not supported by this emulator.")),
        KmsError::InvalidInput(m) => invalid(m),
        KmsError::WrongKeyType => precondition(format!("{name} does not support this operation.")),
        KmsError::KeyExists => err(
            ErrorKind::AlreadyExists,
            "ALREADY_EXISTS",
            format!("{name} already exists."),
        ),
        other => CloudError::internal(format!("{other:?}")),
    }
}

pub fn state_name(s: VersionState) -> &'static str {
    match s {
        VersionState::Enabled => "ENABLED",
        VersionState::Disabled => "DISABLED",
        VersionState::PendingDestruction => "DESTROY_SCHEDULED",
        VersionState::Destroyed => "DESTROYED",
    }
}

/// What a version's algorithm does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Use {
    Symmetric,
    Sign { pss: bool, hash: Hash },
    Ecdsa(Hash),
    Decrypt(Hash),
    Mac(Hash),
}

fn hash(name: &str) -> Result<Hash, CloudError> {
    match name {
        "SHA1" => Ok(Hash::Sha1),
        "SHA256" => Ok(Hash::Sha256),
        "SHA384" => Ok(Hash::Sha384),
        "SHA512" => Ok(Hash::Sha512),
        other => Err(invalid(format!(
            "The digest {other} is not supported by this emulator."
        ))),
    }
}

/// The engine spec and use of a `CryptoKeyVersionAlgorithm`.
pub fn algorithm(name: &str) -> Result<(KeySpec, Use), CloudError> {
    let unsupported = || {
        invalid(format!(
            "The algorithm {name} is not supported by this emulator."
        ))
    };
    let parts: Vec<&str> = name.split('_').collect();
    let bits = |s: &str| s.parse::<u32>().map_err(|_| unsupported());
    Ok(match parts.as_slice() {
        ["GOOGLE", "SYMMETRIC", "ENCRYPTION"] => (KeySpec::Symmetric, Use::Symmetric),
        ["RSA", "SIGN", pad @ ("PSS" | "PKCS1"), size, h] => (
            KeySpec::Rsa(bits(size)?),
            Use::Sign {
                pss: *pad == "PSS",
                hash: hash(h)?,
            },
        ),
        ["RSA", "DECRYPT", "OAEP", size, h] => (KeySpec::Rsa(bits(size)?), Use::Decrypt(hash(h)?)),
        ["EC", "SIGN", "P256", "SHA256"] => (KeySpec::EcP256, Use::Ecdsa(Hash::Sha256)),
        ["EC", "SIGN", "P384", "SHA384"] => (KeySpec::EcP384, Use::Ecdsa(Hash::Sha384)),
        ["HMAC", h @ ("SHA256" | "SHA384" | "SHA512")] => {
            let h = hash(h)?;
            (KeySpec::Hmac(h.size() as u32 * 8), Use::Mac(h))
        }
        _ => return Err(unsupported()),
    })
}

pub fn purpose_allows(purpose: &str, u: Use) -> bool {
    matches!(
        (purpose, u),
        ("ENCRYPT_DECRYPT", Use::Symmetric)
            | ("ASYMMETRIC_SIGN", Use::Sign { .. } | Use::Ecdsa(_))
            | ("ASYMMETRIC_DECRYPT", Use::Decrypt(_))
            | ("MAC", Use::Mac(_))
    )
}

pub fn bytes(v: &Value, field: &str) -> Result<Vec<u8>, CloudError> {
    match v[field].as_str() {
        None => Ok(Vec::new()),
        Some(s) => B64
            .decode(s)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(s))
            .map_err(|_| invalid(format!("{field} is not valid base64."))),
    }
}

pub fn required(v: &Value, field: &str) -> Result<Vec<u8>, CloudError> {
    if v[field].is_null() {
        return Err(invalid(format!("{field} is required.")));
    }
    bytes(v, field)
}

pub fn enc(b: &[u8]) -> String {
    B64.encode(b)
}

pub fn crc(b: &[u8]) -> Value {
    json!(crc32c(b).to_string())
}

/// Checks a request's `<field>Crc32c` against the data; returns whether one was given.
pub fn check_crc(body: &Value, field: &str, data: &[u8]) -> Result<bool, CloudError> {
    let v = &body[format!("{field}Crc32c")];
    let given = match v {
        Value::String(s) => s.parse::<u64>().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    };
    match given {
        None => Ok(false),
        Some(c) if c == u64::from(crc32c(data)) => Ok(true),
        Some(_) => Err(invalid(format!(
            "The checksum in field {field}_crc32c did not match the data in field {field}."
        ))),
    }
}

const PURPOSES: &[(i64, &str)] = &[
    (1, "ENCRYPT_DECRYPT"),
    (5, "ASYMMETRIC_SIGN"),
    (6, "ASYMMETRIC_DECRYPT"),
    (7, "RAW_ENCRYPT_DECRYPT"),
    (9, "MAC"),
    (10, "KEY_ENCAPSULATION"),
    (11, "AES_WRAPPING"),
];
const ALGORITHMS: &[(i64, &str)] = &[
    (1, "GOOGLE_SYMMETRIC_ENCRYPTION"),
    (2, "RSA_SIGN_PSS_2048_SHA256"),
    (3, "RSA_SIGN_PSS_3072_SHA256"),
    (4, "RSA_SIGN_PSS_4096_SHA256"),
    (15, "RSA_SIGN_PSS_4096_SHA512"),
    (5, "RSA_SIGN_PKCS1_2048_SHA256"),
    (6, "RSA_SIGN_PKCS1_3072_SHA256"),
    (7, "RSA_SIGN_PKCS1_4096_SHA256"),
    (16, "RSA_SIGN_PKCS1_4096_SHA512"),
    (8, "RSA_DECRYPT_OAEP_2048_SHA256"),
    (9, "RSA_DECRYPT_OAEP_3072_SHA256"),
    (10, "RSA_DECRYPT_OAEP_4096_SHA256"),
    (17, "RSA_DECRYPT_OAEP_4096_SHA512"),
    (37, "RSA_DECRYPT_OAEP_2048_SHA1"),
    (38, "RSA_DECRYPT_OAEP_3072_SHA1"),
    (39, "RSA_DECRYPT_OAEP_4096_SHA1"),
    (12, "EC_SIGN_P256_SHA256"),
    (13, "EC_SIGN_P384_SHA384"),
    (31, "EC_SIGN_SECP256K1_SHA256"),
    (40, "EC_SIGN_ED25519"),
    (32, "HMAC_SHA256"),
    (33, "HMAC_SHA1"),
    (34, "HMAC_SHA384"),
    (35, "HMAC_SHA512"),
    (36, "HMAC_SHA224"),
    (19, "AES_256_GCM"),
    (41, "AES_128_GCM"),
];
const STATES: &[(i64, &str)] = &[
    (1, "ENABLED"),
    (2, "DISABLED"),
    (3, "DESTROYED"),
    (4, "DESTROY_SCHEDULED"),
];
const PROTECTION: &[(i64, &str)] = &[
    (1, "SOFTWARE"),
    (2, "HSM"),
    (3, "EXTERNAL"),
    (4, "EXTERNAL_VPC"),
];
const IMPORT_METHODS: &[(i64, &str)] = &[
    (1, "RSA_OAEP_3072_SHA1_AES_256"),
    (2, "RSA_OAEP_4096_SHA1_AES_256"),
    (3, "RSA_OAEP_3072_SHA256_AES_256"),
    (4, "RSA_OAEP_4096_SHA256_AES_256"),
    (5, "RSA_OAEP_3072_SHA256"),
    (6, "RSA_OAEP_4096_SHA256"),
];

/// Rewrites enums sent as numbers (`$alt=json;enum-encoding=int`) to their names.
pub fn enum_names(body: &mut Value) {
    fn fix(v: &mut Value, table: &[(i64, &str)]) {
        if let Some(n) = v.as_i64() {
            if let Some((_, name)) = table.iter().find(|(i, _)| *i == n) {
                *v = json!(name);
            }
        }
    }
    fn walk(v: &mut Value) {
        let Some(o) = v.as_object_mut() else {
            return;
        };
        for (k, v) in o.iter_mut() {
            match k.as_str() {
                "purpose" => fix(v, PURPOSES),
                "algorithm" => fix(v, ALGORITHMS),
                "state" => fix(v, STATES),
                "protectionLevel" => fix(v, PROTECTION),
                "importMethod" => fix(v, IMPORT_METHODS),
                _ => walk(v),
            }
        }
    }
    walk(body);
}
