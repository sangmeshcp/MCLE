//! New SSH key pairs: the private key as the text a client saves, the public key as the
//! `authorized_keys` blob.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::pkcs8::EncodePrivateKey;
use rsa::traits::PublicKeyParts;

pub struct SshKeyPair {
    /// PEM armoured: PKCS#1 for RSA, the OpenSSH format for ED25519.
    pub private: String,
    /// `ssh-rsa AAAA...` or `ssh-ed25519 AAAA...`.
    pub public: String,
    /// The PKCS#8 DER of an RSA private key; empty for ED25519.
    pub pkcs8: Vec<u8>,
}

fn armour(label: &str, der: &[u8], width: usize) -> String {
    let body = STANDARD.encode(der);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(width)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

fn field(out: &mut Vec<u8>, value: &[u8]) {
    out.extend((value.len() as u32).to_be_bytes());
    out.extend_from_slice(value);
}

/// An SSH `mpint`: big endian, with a zero byte when the top bit is set.
fn integer(out: &mut Vec<u8>, value: &[u8]) {
    if value.first().is_some_and(|b| b & 0x80 != 0) {
        field(out, &[&[0u8], value].concat());
    } else {
        field(out, value);
    }
}

fn line(kind: &str, blob: &[u8]) -> String {
    format!("{kind} {}", STANDARD.encode(blob))
}

/// A fresh 2048-bit RSA key. `None` only if the system RNG fails.
pub fn rsa_key_pair() -> Option<SshKeyPair> {
    let private = crate::rsa_signer::new_rsa(2048)?;
    let mut blob = Vec::new();
    field(&mut blob, b"ssh-rsa");
    integer(&mut blob, &private.e_bytes());
    integer(&mut blob, &private.n_bytes());
    Some(SshKeyPair {
        private: armour(
            "RSA PRIVATE KEY",
            private.to_pkcs1_der().ok()?.as_bytes(),
            64,
        ),
        public: line("ssh-rsa", &blob),
        pkcs8: private.to_pkcs8_der().ok()?.as_bytes().to_vec(),
    })
}

/// A fresh ED25519 key. `None` only if the system RNG fails.
pub fn ed25519_key_pair() -> Option<SshKeyPair> {
    let rng = SystemRandom::new();
    let mut seed = [0u8; 32];
    let mut check = [0u8; 4];
    rng.fill(&mut seed).ok()?;
    rng.fill(&mut check).ok()?;
    let pair = Ed25519KeyPair::from_seed_unchecked(&seed).ok()?;
    let public = pair.public_key().as_ref();
    let mut blob = Vec::new();
    field(&mut blob, b"ssh-ed25519");
    field(&mut blob, public);

    // The `openssh-key-v1` container, unencrypted.
    let mut secret = [check, check].concat();
    field(&mut secret, b"ssh-ed25519");
    field(&mut secret, public);
    field(&mut secret, &[&seed[..], public].concat());
    field(&mut secret, b"");
    for pad in 1..=(8 - secret.len() % 8) % 8 {
        secret.push(pad as u8);
    }
    let mut out = b"openssh-key-v1\0".to_vec();
    field(&mut out, b"none");
    field(&mut out, b"none");
    field(&mut out, b"");
    out.extend(1u32.to_be_bytes());
    field(&mut out, &blob);
    field(&mut out, &secret);
    Some(SshKeyPair {
        private: armour("OPENSSH PRIVATE KEY", &out, 70),
        public: line("ssh-ed25519", &blob),
        pkcs8: Vec::new(),
    })
}
