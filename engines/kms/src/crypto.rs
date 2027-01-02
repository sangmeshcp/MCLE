//! The cryptographic primitives behind the engine.

use crate::{KeySpec, KmsError, Message, Padding, PublicKey, SignAlg};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use ring::{aead, digest, hmac as rhmac, signature as rsig};
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey};
use rsa::sha2::{Sha256, Sha384, Sha512};
use rsa::traits::PublicKeyParts;
use rsa::{BoxedUint, Pkcs1v15Encrypt, Pkcs1v15Sign, PrivateKey, Pss};
use serde_json::json;

const P256_SPKI: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];
const P384_SPKI: [u8; 23] = [
    0x30, 0x76, 0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x05, 0x2b,
    0x81, 0x04, 0x00, 0x22, 0x03, 0x62, 0x00,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    fn ring(self) -> &'static digest::Algorithm {
        match self {
            Hash::Sha1 => &digest::SHA1_FOR_LEGACY_USE_ONLY,
            Hash::Sha256 => &digest::SHA256,
            Hash::Sha384 => &digest::SHA384,
            Hash::Sha512 => &digest::SHA512,
        }
    }

    pub fn size(self) -> usize {
        self.ring().output_len()
    }

    pub fn digest(self, data: &[u8]) -> Vec<u8> {
        digest::digest(self.ring(), data).as_ref().to_vec()
    }
}

fn unsupported(what: impl Into<String>) -> KmsError {
    KmsError::Unsupported(what.into())
}

/// The system RNG (through `ring`) for the `rsa` crate.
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

pub fn random(n: usize) -> Result<Vec<u8>, KmsError> {
    let mut b = vec![0u8; n];
    SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| KmsError::Store("system RNG failed".into()))?;
    Ok(b)
}

fn p256_key(m: &[u8]) -> Result<p256::ecdsa::SigningKey, KmsError> {
    p256::ecdsa::SigningKey::from_slice(m)
        .map_err(|_| KmsError::InvalidInput("invalid P-256 key".into()))
}

fn rsa_key(m: &[u8]) -> Result<PrivateKey, KmsError> {
    PrivateKey::from_pkcs8_der(m).map_err(|_| KmsError::InvalidInput("invalid RSA key".into()))
}

pub fn generate(spec: KeySpec) -> Result<Vec<u8>, KmsError> {
    match spec {
        KeySpec::Symmetric => random(32),
        KeySpec::Hmac(bits) => {
            if !(224..=512).contains(&bits) {
                return Err(unsupported(format!("HMAC key size {bits}")));
            }
            random(bits as usize / 8)
        }
        KeySpec::Rsa(bits) => {
            if ![2048, 3072, 4096].contains(&bits) {
                return Err(unsupported(format!("RSA key size {bits}")));
            }
            let k = PrivateKey::new(&mut SystemRng, bits as usize)
                .map_err(|e| KmsError::Store(e.to_string()))?;
            k.to_pkcs8_der()
                .map(|d| d.as_bytes().to_vec())
                .map_err(|e| KmsError::Store(e.to_string()))
        }
        KeySpec::EcP256 => loop {
            let b = random(32)?;
            if p256_key(&b).is_ok() {
                return Ok(b);
            }
        },
        KeySpec::EcP384 => {
            let rng = SystemRandom::new();
            rsig::EcdsaKeyPair::generate_pkcs8(&rsig::ECDSA_P384_SHA384_ASN1_SIGNING, &rng)
                .map(|d| d.as_ref().to_vec())
                .map_err(|_| KmsError::Store("EC key generation failed".into()))
        }
    }
}

/// Checks caller-supplied material: raw bytes for symmetric and HMAC keys, PKCS#8 DER for
/// asymmetric keys. P-256 keys are stored as their scalar.
pub fn check_import(spec: KeySpec, m: Vec<u8>) -> Result<Vec<u8>, KmsError> {
    let bad =
        |what: &str| KmsError::InvalidInput(format!("The key material is not a valid {what}"));
    match spec {
        KeySpec::Symmetric if m.len() == 32 => Ok(m),
        KeySpec::Symmetric => Err(bad("256-bit symmetric key")),
        KeySpec::Hmac(bits) if m.len() * 8 == bits as usize => Ok(m),
        KeySpec::Hmac(_) => Err(bad("HMAC key of the key's size")),
        KeySpec::Rsa(bits) => {
            let k = rsa_key(&m).map_err(|_| bad("PKCS#8 RSA private key"))?;
            if k.size() * 8 != bits as usize {
                return Err(bad("RSA key of the key's size"));
            }
            Ok(m)
        }
        KeySpec::EcP256 => {
            use p256::pkcs8::DecodePrivateKey as _;
            let k = p256::ecdsa::SigningKey::from_pkcs8_der(&m)
                .map_err(|_| bad("PKCS#8 P-256 private key"))?;
            Ok(k.to_bytes().to_vec())
        }
        KeySpec::EcP384 => {
            rsig::EcdsaKeyPair::from_pkcs8(
                &rsig::ECDSA_P384_SHA384_ASN1_SIGNING,
                &m,
                &SystemRandom::new(),
            )
            .map_err(|_| bad("PKCS#8 P-384 private key"))?;
            Ok(m)
        }
    }
}

pub fn seal(key: &[u8], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, KmsError> {
    let k = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key)
            .map_err(|_| KmsError::Store("bad key".into()))?,
    );
    let nonce = random(aead::NONCE_LEN)?;
    let mut buf = plaintext.to_vec();
    let n = aead::Nonce::try_assume_unique_for_key(&nonce)
        .map_err(|_| KmsError::Store("bad nonce".into()))?;
    k.seal_in_place_append_tag(n, aead::Aad::from(aad), &mut buf)
        .map_err(|_| KmsError::Store("encryption failed".into()))?;
    let mut out = nonce;
    out.extend_from_slice(&buf);
    Ok(out)
}

pub fn open(key: &[u8], sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>, KmsError> {
    if sealed.len() < aead::NONCE_LEN + aead::AES_256_GCM.tag_len() {
        return Err(KmsError::InvalidCiphertext);
    }
    let k = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key)
            .map_err(|_| KmsError::Store("bad key".into()))?,
    );
    let (nonce, ct) = sealed.split_at(aead::NONCE_LEN);
    let n =
        aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| KmsError::InvalidCiphertext)?;
    let mut buf = ct.to_vec();
    let pt = k
        .open_in_place(n, aead::Aad::from(aad), &mut buf)
        .map_err(|_| KmsError::InvalidCiphertext)?;
    Ok(pt.to_vec())
}

fn mgf1(hash: Hash, seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + hash.size());
    let mut counter: u32 = 0;
    while out.len() < len {
        let mut input = seed.to_vec();
        input.extend_from_slice(&counter.to_be_bytes());
        out.extend(hash.digest(&input));
        counter += 1;
    }
    out.truncate(len);
    out
}

/// RSAES-OAEP encoding (RFC 8017 §7.1.1) with the same hash for the label and MGF1.
fn oaep_encode(hash: Hash, k: usize, msg: &[u8]) -> Result<Vec<u8>, KmsError> {
    let h = hash.size();
    if msg.len() + 2 * h + 2 > k {
        return Err(KmsError::InvalidInput(
            "The plaintext is too long for the key".into(),
        ));
    }
    let mut db = hash.digest(b"");
    db.resize(k - msg.len() - h - 2, 0);
    db.push(1);
    db.extend_from_slice(msg);
    let seed = random(h)?;
    for (d, m) in db.iter_mut().zip(mgf1(hash, &seed, k - h - 1)) {
        *d ^= m;
    }
    let mut masked_seed = seed;
    for (s, m) in masked_seed.iter_mut().zip(mgf1(hash, &db, h)) {
        *s ^= m;
    }
    let mut em = vec![0u8];
    em.extend(masked_seed);
    em.extend(db);
    Ok(em)
}

fn oaep_decode(hash: Hash, em: &[u8]) -> Result<Vec<u8>, KmsError> {
    let h = hash.size();
    if em.len() < 2 * h + 2 || em[0] != 0 {
        return Err(KmsError::InvalidCiphertext);
    }
    let (masked_seed, masked_db) = em[1..].split_at(h);
    let mut seed = masked_seed.to_vec();
    for (s, m) in seed.iter_mut().zip(mgf1(hash, masked_db, h)) {
        *s ^= m;
    }
    let mut db = masked_db.to_vec();
    for (d, m) in db.iter_mut().zip(mgf1(hash, &seed, masked_db.len())) {
        *d ^= m;
    }
    if db[..h] != hash.digest(b"")[..] {
        return Err(KmsError::InvalidCiphertext);
    }
    let rest = &db[h..];
    let one = rest
        .iter()
        .position(|b| *b != 0)
        .filter(|i| rest[*i] == 1)
        .ok_or(KmsError::InvalidCiphertext)?;
    Ok(rest[one + 1..].to_vec())
}

fn to_uint(bytes: &[u8], key: &PrivateKey) -> Result<BoxedUint, KmsError> {
    let precision = key.n().as_ref().bits_precision();
    BoxedUint::from_be_slice(bytes, precision).map_err(|_| KmsError::InvalidCiphertext)
}

fn fixed_be(v: &BoxedUint, k: usize) -> Vec<u8> {
    let b = v.to_be_bytes();
    let b = &b[b.len().saturating_sub(k)..];
    let mut out = vec![0u8; k - b.len()];
    out.extend_from_slice(b);
    out
}

pub fn rsa_encrypt(m: &[u8], padding: Padding, msg: &[u8]) -> Result<Vec<u8>, KmsError> {
    let key = rsa_key(m)?;
    let k = key.size();
    match padding {
        Padding::Pkcs1 => key
            .to_public_key()
            .encrypt(&mut SystemRng, Pkcs1v15Encrypt, msg)
            .map_err(|_| KmsError::InvalidInput("The plaintext is too long for the key".into())),
        Padding::Oaep(hash) => {
            let em = oaep_encode(hash, k, msg)?;
            let c = rsa::hazmat::rsa_encrypt(key.as_public_key(), &to_uint(&em, &key)?)
                .map_err(|e| KmsError::Store(e.to_string()))?;
            Ok(fixed_be(&c, k))
        }
    }
}

pub fn rsa_decrypt(m: &[u8], padding: Padding, ct: &[u8]) -> Result<Vec<u8>, KmsError> {
    let key = rsa_key(m)?;
    let k = key.size();
    if ct.len() != k {
        return Err(KmsError::InvalidCiphertext);
    }
    match padding {
        Padding::Pkcs1 => key
            .decrypt(Pkcs1v15Encrypt, ct)
            .map_err(|_| KmsError::InvalidCiphertext),
        Padding::Oaep(hash) => {
            let p = rsa::hazmat::rsa_decrypt(Some(&mut SystemRng), &key, &to_uint(ct, &key)?)
                .map_err(|_| KmsError::InvalidCiphertext)?;
            oaep_decode(hash, &fixed_be(&p, k))
        }
    }
}

fn hashed<'a>(alg: SignAlg, msg: Message<'a>) -> Result<std::borrow::Cow<'a, [u8]>, KmsError> {
    let h = alg.hash();
    match msg {
        Message::Raw(m) => Ok(h.digest(m).into()),
        Message::Digest(d) if d.len() == h.size() => Ok(d.into()),
        Message::Digest(_) => Err(KmsError::InvalidInput(format!(
            "The digest must be {} bytes",
            h.size()
        ))),
    }
}

fn wrong_alg() -> KmsError {
    KmsError::InvalidInput("The signing algorithm does not match the key".into())
}

pub fn sign(spec: KeySpec, m: &[u8], alg: SignAlg, msg: Message) -> Result<Vec<u8>, KmsError> {
    match (spec, alg) {
        (KeySpec::Rsa(_), SignAlg::RsaPkcs1(h) | SignAlg::RsaPss(h)) => {
            let key = rsa_key(m)?;
            let d = hashed(alg, msg)?;
            let pss = matches!(alg, SignAlg::RsaPss(_));
            let r = match (h, pss) {
                (Hash::Sha256, false) => key.sign(Pkcs1v15Sign::new::<Sha256>(), &d),
                (Hash::Sha384, false) => key.sign(Pkcs1v15Sign::new::<Sha384>(), &d),
                (Hash::Sha512, false) => key.sign(Pkcs1v15Sign::new::<Sha512>(), &d),
                (Hash::Sha256, true) => key.sign_with_rng(&mut SystemRng, Pss::<Sha256>::new(), &d),
                (Hash::Sha384, true) => key.sign_with_rng(&mut SystemRng, Pss::<Sha384>::new(), &d),
                (Hash::Sha512, true) => key.sign_with_rng(&mut SystemRng, Pss::<Sha512>::new(), &d),
                (Hash::Sha1, _) => return Err(unsupported("SHA-1 signatures")),
            };
            r.map_err(|e| KmsError::Store(e.to_string()))
        }
        (KeySpec::EcP256, SignAlg::Ecdsa(_)) => {
            use p256::ecdsa::signature::hazmat::PrehashSigner;
            let d = hashed(alg, msg)?;
            let sig: p256::ecdsa::Signature = p256_key(m)?
                .sign_prehash(&d)
                .map_err(|e| KmsError::Store(e.to_string()))?;
            Ok(sig.to_der().to_bytes().to_vec())
        }
        (KeySpec::EcP384, SignAlg::Ecdsa(Hash::Sha384)) => {
            let Message::Raw(raw) = msg else {
                return Err(unsupported("signing a precomputed digest with a P-384 key"));
            };
            let rng = SystemRandom::new();
            let pair =
                rsig::EcdsaKeyPair::from_pkcs8(&rsig::ECDSA_P384_SHA384_ASN1_SIGNING, m, &rng)
                    .map_err(|_| KmsError::Store("invalid P-384 key".into()))?;
            pair.sign(&rng, raw)
                .map(|s| s.as_ref().to_vec())
                .map_err(|_| KmsError::Store("signing failed".into()))
        }
        _ => Err(wrong_alg()),
    }
}

pub fn verify(
    spec: KeySpec,
    spki: &[u8],
    alg: SignAlg,
    msg: Message,
    sig: &[u8],
) -> Result<bool, KmsError> {
    match (spec, alg) {
        (KeySpec::Rsa(_), SignAlg::RsaPkcs1(h) | SignAlg::RsaPss(h)) => {
            use rsa::pkcs8::DecodePublicKey;
            let key = rsa::PublicKey::from_public_key_der(spki)
                .map_err(|_| KmsError::Store("invalid public key".into()))?;
            let d = hashed(alg, msg)?;
            let pss = matches!(alg, SignAlg::RsaPss(_));
            let r = match (h, pss) {
                (Hash::Sha256, false) => key.verify(Pkcs1v15Sign::new::<Sha256>(), &d, sig),
                (Hash::Sha384, false) => key.verify(Pkcs1v15Sign::new::<Sha384>(), &d, sig),
                (Hash::Sha512, false) => key.verify(Pkcs1v15Sign::new::<Sha512>(), &d, sig),
                (Hash::Sha256, true) => key.verify(Pss::<Sha256>::new(), &d, sig),
                (Hash::Sha384, true) => key.verify(Pss::<Sha384>::new(), &d, sig),
                (Hash::Sha512, true) => key.verify(Pss::<Sha512>::new(), &d, sig),
                (Hash::Sha1, _) => return Err(unsupported("SHA-1 signatures")),
            };
            Ok(r.is_ok())
        }
        (KeySpec::EcP256, SignAlg::Ecdsa(_)) => {
            use p256::ecdsa::signature::hazmat::PrehashVerifier;
            let d = hashed(alg, msg)?;
            let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(&spki[P256_SPKI.len()..])
                .map_err(|_| KmsError::Store("invalid public key".into()))?;
            let Ok(s) = p256::ecdsa::Signature::from_der(sig) else {
                return Ok(false);
            };
            Ok(key.verify_prehash(&d, &s).is_ok())
        }
        (KeySpec::EcP384, SignAlg::Ecdsa(Hash::Sha384)) => {
            let Message::Raw(raw) = msg else {
                return Err(unsupported(
                    "verifying a precomputed digest with a P-384 key",
                ));
            };
            let key = rsig::UnparsedPublicKey::new(
                &rsig::ECDSA_P384_SHA384_ASN1,
                &spki[P384_SPKI.len()..],
            );
            Ok(key.verify(raw, sig).is_ok())
        }
        _ => Err(wrong_alg()),
    }
}

pub fn hmac(m: &[u8], hash: Hash, msg: &[u8]) -> Result<Vec<u8>, KmsError> {
    let alg = match hash {
        Hash::Sha256 => rhmac::HMAC_SHA256,
        Hash::Sha384 => rhmac::HMAC_SHA384,
        Hash::Sha512 => rhmac::HMAC_SHA512,
        Hash::Sha1 => return Err(unsupported("HMAC-SHA1")),
    };
    Ok(rhmac::sign(&rhmac::Key::new(alg, m), msg).as_ref().to_vec())
}

fn b64(b: &[u8]) -> String {
    B64URL.encode(b)
}

fn strip_zeros(b: &[u8]) -> &[u8] {
    let i = b.iter().position(|x| *x != 0).unwrap_or(b.len());
    &b[i..]
}

pub fn public(spec: KeySpec, m: &[u8]) -> Result<PublicKey, KmsError> {
    match spec {
        KeySpec::Rsa(_) => {
            let key = rsa_key(m)?;
            let p = key.to_public_key();
            let der = p
                .to_public_key_der()
                .map_err(|e| KmsError::Store(e.to_string()))?;
            Ok(PublicKey {
                der: der.as_bytes().to_vec(),
                jwk: json!({
                    "kty": "RSA",
                    "n": b64(strip_zeros(&p.n().as_ref().to_be_bytes())),
                    "e": b64(strip_zeros(&p.e().to_be_bytes())),
                }),
            })
        }
        KeySpec::EcP256 => {
            let point = p256_key(m)?.verifying_key().to_sec1_bytes().to_vec();
            Ok(ec_public(&P256_SPKI, "P-256", &point, 32))
        }
        KeySpec::EcP384 => {
            use rsig::KeyPair;
            let pair = rsig::EcdsaKeyPair::from_pkcs8(
                &rsig::ECDSA_P384_SHA384_ASN1_SIGNING,
                m,
                &SystemRandom::new(),
            )
            .map_err(|_| KmsError::Store("invalid P-384 key".into()))?;
            Ok(ec_public(
                &P384_SPKI,
                "P-384",
                pair.public_key().as_ref(),
                48,
            ))
        }
        _ => Err(KmsError::WrongKeyType),
    }
}

/// The x coordinate of `peer` multiplied by the private scalar `m`.
pub fn p256_shared_secret(m: &[u8], peer: &[u8]) -> Result<Vec<u8>, KmsError> {
    use p256::pkcs8::DecodePublicKey as _;
    let bad = || KmsError::InvalidInput("PublicKey is not a P-256 public key".into());
    let peer = p256::PublicKey::from_public_key_der(peer).map_err(|_| bad())?;
    let secret = p256::SecretKey::from_slice(m)
        .map_err(|_| KmsError::InvalidInput("invalid P-256 key".into()))?;
    let point = (peer.to_projective() * *secret.to_nonzero_scalar()).to_affine();
    let point = p256::PublicKey::from_affine(point).map_err(|_| bad())?;
    Ok(point.to_sec1_bytes()[1..33].to_vec())
}

/// A fresh key pair outside any key: PKCS#8 DER of the private key, and the public key.
pub fn key_pair(spec: KeySpec) -> Result<(Vec<u8>, PublicKey), KmsError> {
    let m = generate(spec)?;
    let pk = public(spec, &m)?;
    let der = match spec {
        KeySpec::EcP256 => {
            use p256::pkcs8::EncodePrivateKey as _;
            p256_key(&m)?
                .to_pkcs8_der()
                .map(|d| d.as_bytes().to_vec())
                .map_err(|e| KmsError::Store(e.to_string()))?
        }
        _ => m,
    };
    Ok((der, pk))
}

fn ec_public(prefix: &[u8], crv: &str, point: &[u8], len: usize) -> PublicKey {
    let mut der = prefix.to_vec();
    der.extend_from_slice(point);
    PublicKey {
        der,
        jwk: json!({
            "kty": "EC",
            "crv": crv,
            "x": b64(&point[1..1 + len]),
            "y": b64(&point[1 + len..]),
        }),
    }
}

/// A DER ECDSA signature as the fixed-size `r || s` that JWS uses (`size` bytes each).
pub fn der_to_fixed(der: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut i = 2usize;
    if der.first() != Some(&0x30) {
        return None;
    }
    if der.get(1)? & 0x80 != 0 {
        i += (der[1] & 0x7f) as usize;
    }
    let mut out = Vec::with_capacity(2 * size);
    for _ in 0..2 {
        if *der.get(i)? != 0x02 {
            return None;
        }
        let n = *der.get(i + 1)? as usize;
        let v = strip_zeros(der.get(i + 2..i + 2 + n)?);
        if v.len() > size {
            return None;
        }
        out.extend(std::iter::repeat_n(0u8, size - v.len()));
        out.extend_from_slice(v);
        i += 2 + n;
    }
    Some(out)
}

/// A fixed-size `r || s` ECDSA signature as DER.
pub fn fixed_to_der(fixed: &[u8]) -> Vec<u8> {
    let half = fixed.len() / 2;
    let mut body = Vec::new();
    for part in [&fixed[..half], &fixed[half..]] {
        let v = strip_zeros(part);
        let mut int = Vec::new();
        if v.first().is_none_or(|b| b & 0x80 != 0) {
            int.push(0);
        }
        int.extend_from_slice(v);
        body.push(0x02);
        body.push(int.len() as u8);
        body.extend(int);
    }
    let mut out = vec![0x30];
    if body.len() >= 0x80 {
        out.push(0x81);
    }
    out.push(body.len() as u8);
    out.extend(body);
    out
}
