#![forbid(unsafe_code)]
//! Keys shared by every key-management facade: key versions with real key material, version
//! states and scheduled destruction, and the cryptographic operations on them (authenticated
//! symmetric encryption, RSA encryption, RSA and ECDSA signatures, HMAC). Facades keep the
//! key's own metadata (CRUD records) and map these results to their wire shapes.

mod crypto;

pub use crypto::{der_to_fixed, fixed_to_der, Hash};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Mutex;
use time::OffsetDateTime;

const NS: &str = "kms";
const MAGIC: &[u8; 3] = b"MK1";

static WRITE: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeySpec {
    /// AES-256-GCM.
    Symmetric,
    Rsa(u32),
    EcP256,
    EcP384,
    /// HMAC with a key of this many bits.
    Hmac(u32),
}

impl KeySpec {
    pub fn is_asymmetric(self) -> bool {
        matches!(self, KeySpec::Rsa(_) | KeySpec::EcP256 | KeySpec::EcP384)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VersionState {
    Enabled,
    Disabled,
    PendingDestruction,
    Destroyed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    /// 1-based creation order.
    pub seq: u64,
    pub state: VersionState,
    /// Key material, base64: raw bytes for symmetric and HMAC keys, PKCS#8 for RSA and P-384,
    /// the scalar for P-256. `None` once destroyed.
    material: Option<String>,
    /// The material was supplied by the caller.
    pub imported: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub destroy_at: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub destroyed: Option<OffsetDateTime>,
    /// Facade-specific fields stored with the version.
    #[serde(default)]
    pub meta: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Key {
    pub spec: KeySpec,
    pub versions: Vec<Version>,
    /// The version new encryptions and signatures use.
    pub primary: String,
    pub next_seq: u64,
}

impl Key {
    pub fn version(&self, id: &str) -> Option<&Version> {
        self.versions.iter().find(|v| v.id == id)
    }

    pub fn primary(&self) -> Option<&Version> {
        self.version(&self.primary)
    }

    fn version_mut(&mut self, id: &str) -> Result<&mut Version, KmsError> {
        self.versions
            .iter_mut()
            .find(|v| v.id == id)
            .ok_or(KmsError::NoSuchVersion)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Padding {
    Oaep(Hash),
    Pkcs1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignAlg {
    RsaPkcs1(Hash),
    RsaPss(Hash),
    /// DER-encoded signatures.
    Ecdsa(Hash),
}

impl SignAlg {
    pub fn hash(self) -> Hash {
        match self {
            SignAlg::RsaPkcs1(h) | SignAlg::RsaPss(h) | SignAlg::Ecdsa(h) => h,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Message<'a> {
    Raw(&'a [u8]),
    /// Already hashed with the algorithm's hash.
    Digest(&'a [u8]),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KmsError {
    NoSuchKey,
    NoSuchVersion,
    KeyExists,
    /// The version is not enabled.
    NotEnabled(VersionState),
    /// The operation does not apply to this kind of key.
    WrongKeyType,
    /// The algorithm or key size is not supported.
    Unsupported(String),
    InvalidCiphertext,
    /// The input does not fit the key (too long, or a digest of the wrong size).
    InvalidInput(String),
    Store(String),
}

impl From<CloudError> for KmsError {
    fn from(e: CloudError) -> Self {
        KmsError::Store(e.message)
    }
}

/// The public half of a key version.
#[derive(Clone, Debug, PartialEq)]
pub struct PublicKey {
    /// DER `SubjectPublicKeyInfo`.
    pub der: Vec<u8>,
    /// JSON Web Key (`kty`, and `n`/`e` or `crv`/`x`/`y`), without `kid`.
    pub jwk: Value,
}

impl PublicKey {
    pub fn pem(&self) -> String {
        let b = B64.encode(&self.der);
        let lines: Vec<&str> = b
            .as_bytes()
            .chunks(64)
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect();
        format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            lines.join("\n")
        )
    }
}

/// What `decrypt` found in a ciphertext.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decrypted {
    pub key: String,
    pub version: String,
    pub plaintext: Vec<u8>,
}

pub struct KmsEngine {
    store: Store<Key>,
    host: Host,
}

fn usable(v: &Version) -> Result<Vec<u8>, KmsError> {
    if v.state != VersionState::Enabled {
        return Err(KmsError::NotEnabled(v.state));
    }
    v.material
        .as_deref()
        .and_then(|m| B64.decode(m).ok())
        .ok_or(KmsError::NotEnabled(VersionState::Destroyed))
}

fn destroy(v: &mut Version, now: OffsetDateTime) {
    v.state = VersionState::Destroyed;
    v.material = None;
    v.destroy_at = None;
    v.destroyed = Some(now);
}

impl KmsEngine {
    pub fn new(host: &Host) -> Self {
        KmsEngine {
            store: Store::new(host.state.clone(), NS),
            host: host.clone(),
        }
    }

    /// The key with due scheduled destructions applied.
    pub fn get(&self, sb: &SandboxId, key: &str) -> Option<Key> {
        let mut k = self.store.get(sb, key)?;
        if self.settle(&mut k) {
            let _g = WRITE.lock();
            let _ = self.store.put(sb, key, &k);
        }
        Some(k)
    }

    fn settle(&self, k: &mut Key) -> bool {
        let now = self.host.clock.now();
        let mut changed = false;
        for v in &mut k.versions {
            if v.destroy_at.is_some_and(|t| t <= now) {
                destroy(v, now);
                changed = true;
            }
        }
        changed
    }

    fn update<R>(
        &self,
        sb: &SandboxId,
        key: &str,
        f: impl FnOnce(&mut Key, OffsetDateTime) -> Result<R, KmsError>,
    ) -> Result<R, KmsError> {
        let _g = WRITE.lock();
        let mut k = self.store.get(sb, key).ok_or(KmsError::NoSuchKey)?;
        self.settle(&mut k);
        let r = f(&mut k, self.host.clock.now())?;
        self.store.put(sb, key, &k)?;
        Ok(r)
    }

    fn new_version(
        k: &mut Key,
        now: OffsetDateTime,
        material: Option<Vec<u8>>,
    ) -> Result<Version, KmsError> {
        let imported = material.is_some();
        let material = match material {
            Some(m) => crypto::check_import(k.spec, m)?,
            None => crypto::generate(k.spec)?,
        };
        k.next_seq += 1;
        let v = Version {
            id: k.next_seq.to_string(),
            seq: k.next_seq,
            state: VersionState::Enabled,
            material: Some(B64.encode(material)),
            imported,
            created: now,
            destroy_at: None,
            destroyed: None,
            meta: Value::Null,
        };
        k.versions.push(v.clone());
        Ok(v)
    }

    /// Creates `key` with a first, primary version: generated, or `material` when given.
    pub fn create(
        &self,
        sb: &SandboxId,
        key: &str,
        spec: KeySpec,
        material: Option<Vec<u8>>,
    ) -> Result<Version, KmsError> {
        let mut k = Key {
            spec,
            versions: Vec::new(),
            primary: String::new(),
            next_seq: 0,
        };
        let v = Self::new_version(&mut k, self.host.clock.now(), material)?;
        k.primary = v.id.clone();
        let _g = WRITE.lock();
        if !self.store.insert_new(sb, key, &k)? {
            return Err(KmsError::KeyExists);
        }
        Ok(v)
    }

    /// Creates a key with no versions yet, for material imported later.
    pub fn create_empty(&self, sb: &SandboxId, key: &str, spec: KeySpec) -> Result<(), KmsError> {
        let k = Key {
            spec,
            versions: Vec::new(),
            primary: String::new(),
            next_seq: 0,
        };
        let _g = WRITE.lock();
        if !self.store.insert_new(sb, key, &k)? {
            return Err(KmsError::KeyExists);
        }
        Ok(())
    }

    /// Adds a version (generated, or `material`), making it primary when `primary` is set.
    pub fn add_version(
        &self,
        sb: &SandboxId,
        key: &str,
        material: Option<Vec<u8>>,
        primary: bool,
    ) -> Result<Version, KmsError> {
        self.update(sb, key, |k, now| {
            let v = Self::new_version(k, now, material)?;
            if primary || k.primary.is_empty() {
                k.primary = v.id.clone();
            }
            Ok(v)
        })
    }

    /// Replaces the material of version `id` (re-importing the same key material).
    pub fn reimport(
        &self,
        sb: &SandboxId,
        key: &str,
        id: &str,
        material: Vec<u8>,
    ) -> Result<(), KmsError> {
        self.update(sb, key, |k, _| {
            let m = crypto::check_import(k.spec, material)?;
            let v = k.version_mut(id)?;
            v.material = Some(B64.encode(m));
            v.state = VersionState::Enabled;
            v.destroy_at = None;
            v.destroyed = None;
            Ok(())
        })
    }

    pub fn set_primary(&self, sb: &SandboxId, key: &str, id: &str) -> Result<(), KmsError> {
        self.update(sb, key, |k, _| {
            k.version_mut(id)?;
            k.primary = id.to_string();
            Ok(())
        })
    }

    /// Enables or disables a version. Destroyed and pending versions cannot change this way.
    pub fn set_enabled(
        &self,
        sb: &SandboxId,
        key: &str,
        id: &str,
        enabled: bool,
    ) -> Result<Version, KmsError> {
        self.update(sb, key, |k, _| {
            let v = k.version_mut(id)?;
            if matches!(
                v.state,
                VersionState::Destroyed | VersionState::PendingDestruction
            ) {
                return Err(KmsError::NotEnabled(v.state));
            }
            v.state = if enabled {
                VersionState::Enabled
            } else {
                VersionState::Disabled
            };
            Ok(v.clone())
        })
    }

    /// Schedules version `id` for destruction at `at`; `None` destroys it now.
    pub fn schedule_destroy(
        &self,
        sb: &SandboxId,
        key: &str,
        id: &str,
        at: Option<OffsetDateTime>,
    ) -> Result<Version, KmsError> {
        self.update(sb, key, |k, now| {
            let v = k.version_mut(id)?;
            if v.state == VersionState::Destroyed {
                return Err(KmsError::NotEnabled(v.state));
            }
            match at {
                Some(t) if t > now => {
                    v.state = VersionState::PendingDestruction;
                    v.destroy_at = Some(t);
                }
                _ => destroy(v, now),
            }
            Ok(v.clone())
        })
    }

    /// Cancels a scheduled destruction; the version comes back disabled.
    pub fn cancel_destroy(&self, sb: &SandboxId, key: &str, id: &str) -> Result<Version, KmsError> {
        self.update(sb, key, |k, _| {
            let v = k.version_mut(id)?;
            if v.state != VersionState::PendingDestruction {
                return Err(KmsError::NotEnabled(v.state));
            }
            v.state = VersionState::Disabled;
            v.destroy_at = None;
            Ok(v.clone())
        })
    }

    /// Stores facade fields with version `id`.
    pub fn set_meta(
        &self,
        sb: &SandboxId,
        key: &str,
        id: &str,
        meta: Value,
    ) -> Result<(), KmsError> {
        self.update(sb, key, |k, _| {
            k.version_mut(id)?.meta = meta;
            Ok(())
        })
    }

    /// Removes the key and all its versions.
    pub fn delete(&self, sb: &SandboxId, key: &str) -> bool {
        let _g = WRITE.lock();
        self.store.delete(sb, key).is_some()
    }

    fn material(
        &self,
        sb: &SandboxId,
        key: &str,
        version: Option<&str>,
    ) -> Result<(Key, String, Vec<u8>), KmsError> {
        let k = self.get(sb, key).ok_or(KmsError::NoSuchKey)?;
        let id = version.unwrap_or(&k.primary).to_string();
        let v = k.version(&id).ok_or(KmsError::NoSuchVersion)?;
        let m = usable(v)?;
        Ok((k, id, m))
    }

    /// Encrypts with a symmetric key's version (the primary by default). The ciphertext names
    /// the key and version, so `decrypt` needs neither.
    pub fn encrypt(
        &self,
        sb: &SandboxId,
        key: &str,
        version: Option<&str>,
        plaintext: &[u8],
        aad: &[u8],
    ) -> Result<Vec<u8>, KmsError> {
        let (k, id, m) = self.material(sb, key, version)?;
        if k.spec != KeySpec::Symmetric {
            return Err(KmsError::WrongKeyType);
        }
        let sealed = crypto::seal(&m, plaintext, aad)?;
        let mut out = MAGIC.to_vec();
        for part in [key.as_bytes(), id.as_bytes()] {
            out.extend_from_slice(&(part.len() as u16).to_be_bytes());
            out.extend_from_slice(part);
        }
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// The key and version a ciphertext from `encrypt` was made with.
    pub fn ciphertext_key(blob: &[u8]) -> Option<(String, String, &[u8])> {
        let rest = blob.strip_prefix(MAGIC.as_slice())?;
        let mut parts = Vec::new();
        let mut rest = rest;
        for _ in 0..2 {
            let n = u16::from_be_bytes([*rest.first()?, *rest.get(1)?]) as usize;
            let s = std::str::from_utf8(rest.get(2..2 + n)?).ok()?.to_string();
            parts.push(s);
            rest = &rest[2 + n..];
        }
        let id = parts.pop()?;
        let key = parts.pop()?;
        Some((key, id, rest))
    }

    /// Decrypts a ciphertext from `encrypt`, with the same additional authenticated data.
    pub fn decrypt(&self, sb: &SandboxId, blob: &[u8], aad: &[u8]) -> Result<Decrypted, KmsError> {
        let (key, id, sealed) = Self::ciphertext_key(blob).ok_or(KmsError::InvalidCiphertext)?;
        let (k, _, m) = self.material(sb, &key, Some(&id))?;
        if k.spec != KeySpec::Symmetric {
            return Err(KmsError::WrongKeyType);
        }
        let plaintext = crypto::open(&m, sealed, aad)?;
        Ok(Decrypted {
            key,
            version: id,
            plaintext,
        })
    }

    pub fn rsa_encrypt(
        &self,
        sb: &SandboxId,
        key: &str,
        version: Option<&str>,
        padding: Padding,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, KmsError> {
        let (k, _, m) = self.material(sb, key, version)?;
        let KeySpec::Rsa(_) = k.spec else {
            return Err(KmsError::WrongKeyType);
        };
        crypto::rsa_encrypt(&m, padding, plaintext)
    }

    pub fn rsa_decrypt(
        &self,
        sb: &SandboxId,
        key: &str,
        version: Option<&str>,
        padding: Padding,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, KmsError> {
        let (k, _, m) = self.material(sb, key, version)?;
        let KeySpec::Rsa(_) = k.spec else {
            return Err(KmsError::WrongKeyType);
        };
        crypto::rsa_decrypt(&m, padding, ciphertext)
    }

    pub fn sign(
        &self,
        sb: &SandboxId,
        key: &str,
        version: Option<&str>,
        alg: SignAlg,
        msg: Message,
    ) -> Result<Vec<u8>, KmsError> {
        let (k, _, m) = self.material(sb, key, version)?;
        crypto::sign(k.spec, &m, alg, msg)
    }

    /// Whether `signature` is valid. Disabled versions can still verify, as in every cloud
    /// that verifies server-side; destroyed ones cannot.
    pub fn verify(
        &self,
        sb: &SandboxId,
        key: &str,
        version: Option<&str>,
        alg: SignAlg,
        msg: Message,
        signature: &[u8],
    ) -> Result<bool, KmsError> {
        let k = self.get(sb, key).ok_or(KmsError::NoSuchKey)?;
        let v = k
            .version(version.unwrap_or(&k.primary))
            .ok_or(KmsError::NoSuchVersion)?;
        let p = self.public_of(k.spec, v)?;
        crypto::verify(k.spec, &p.der, alg, msg, signature)
    }

    pub fn mac(
        &self,
        sb: &SandboxId,
        key: &str,
        version: Option<&str>,
        hash: Hash,
        msg: &[u8],
    ) -> Result<Vec<u8>, KmsError> {
        let (k, _, m) = self.material(sb, key, version)?;
        let KeySpec::Hmac(_) = k.spec else {
            return Err(KmsError::WrongKeyType);
        };
        crypto::hmac(&m, hash, msg)
    }

    fn public_of(&self, spec: KeySpec, v: &Version) -> Result<PublicKey, KmsError> {
        if !spec.is_asymmetric() {
            return Err(KmsError::WrongKeyType);
        }
        let m = v
            .material
            .as_deref()
            .and_then(|m| B64.decode(m).ok())
            .ok_or(KmsError::NotEnabled(VersionState::Destroyed))?;
        crypto::public(spec, &m)
    }

    /// The public key of an asymmetric key's version (the primary by default).
    pub fn public_key(
        &self,
        sb: &SandboxId,
        key: &str,
        version: Option<&str>,
    ) -> Result<PublicKey, KmsError> {
        let k = self.get(sb, key).ok_or(KmsError::NoSuchKey)?;
        let v = k
            .version(version.unwrap_or(&k.primary))
            .ok_or(KmsError::NoSuchVersion)?;
        self.public_of(k.spec, v)
    }

    /// The ECDH shared secret of a P-256 key's primary version and `peer`, a DER
    /// `SubjectPublicKeyInfo` on the same curve.
    pub fn shared_secret(
        &self,
        sb: &SandboxId,
        key: &str,
        peer: &[u8],
    ) -> Result<Vec<u8>, KmsError> {
        let (k, _, m) = self.material(sb, key, None)?;
        if k.spec != KeySpec::EcP256 {
            return Err(KmsError::WrongKeyType);
        }
        crypto::p256_shared_secret(&m, peer)
    }

    /// A key pair that is not stored: the private key as PKCS#8 DER, and the public key.
    pub fn key_pair(&self, spec: KeySpec) -> Result<(Vec<u8>, PublicKey), KmsError> {
        if !spec.is_asymmetric() {
            return Err(KmsError::WrongKeyType);
        }
        crypto::key_pair(spec)
    }

    /// `n` random bytes.
    pub fn random(&self, n: usize) -> Result<Vec<u8>, KmsError> {
        crypto::random(n)
    }
}

#[cfg(test)]
mod tests;
