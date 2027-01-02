//! A private key as the encrypted PKCS#8 that `ExportCertificate` returns: PBES2 with
//! PBKDF2-HMAC-SHA256 and AES-256-CBC. No AES-CBC is among the dependencies, so the block
//! cipher is here, encryption only; it is not constant-time, which a local emulator can bear.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::num::NonZeroU32;

const ITERATIONS: u32 = 2048;

const PBES2: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0d];
const PBKDF2: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0c];
const HMAC_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, 0x09];
const AES256_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2a];

fn times(mut a: u8, mut b: u8) -> u8 {
    let mut out = 0;
    while b != 0 {
        if b & 1 != 0 {
            out ^= a;
        }
        a = (a << 1) ^ if a & 0x80 != 0 { 0x1b } else { 0 };
        b >>= 1;
    }
    out
}

fn substitution() -> [u8; 256] {
    let mut out = [0; 256];
    for (x, slot) in out.iter_mut().enumerate() {
        // The inverse is x^254; then the affine map.
        let inverse = (0..254).fold(1u8, |a, _| times(a, x as u8));
        *slot = (0..5).fold(0x63, |a, n| a ^ inverse.rotate_left(n));
    }
    out
}

struct Aes256 {
    sbox: [u8; 256],
    keys: [[u8; 4]; 60],
}

impl Aes256 {
    fn new(key: &[u8; 32]) -> Aes256 {
        let sbox = substitution();
        let mut keys = [[0u8; 4]; 60];
        let mut round = 1u8;
        for i in 0..60 {
            if i < 8 {
                keys[i].copy_from_slice(&key[4 * i..4 * i + 4]);
                continue;
            }
            let mut word = keys[i - 1];
            if i % 8 == 0 {
                word.rotate_left(1);
                word = word.map(|b| sbox[usize::from(b)]);
                word[0] ^= round;
                round = times(round, 2);
            } else if i % 8 == 4 {
                word = word.map(|b| sbox[usize::from(b)]);
            }
            for (w, k) in word.iter_mut().zip(keys[i - 8]) {
                *w ^= k;
            }
            keys[i] = word;
        }
        Aes256 { sbox, keys }
    }

    fn add_key(&self, state: &mut [u8; 16], round: usize) {
        for (i, b) in state.iter_mut().enumerate() {
            *b ^= self.keys[4 * round + i / 4][i % 4];
        }
    }

    fn encrypt(&self, state: &mut [u8; 16]) {
        self.add_key(state, 0);
        for round in 1..=14 {
            let old = state.map(|b| self.sbox[usize::from(b)]);
            // Row r moves r columns to the left; the state is held by column.
            for (i, b) in state.iter_mut().enumerate() {
                *b = old[(i + 4 * (i % 4)) % 16];
            }
            if round < 14 {
                for column in state.as_chunks_mut::<4>().0 {
                    let [a, b, c, d] = [column[0], column[1], column[2], column[3]];
                    column[0] = times(a, 2) ^ times(b, 3) ^ c ^ d;
                    column[1] = a ^ times(b, 2) ^ times(c, 3) ^ d;
                    column[2] = a ^ b ^ times(c, 2) ^ times(d, 3);
                    column[3] = times(a, 3) ^ b ^ c ^ times(d, 2);
                }
            }
            self.add_key(state, round);
        }
    }

    /// CBC with PKCS#7 padding.
    fn encrypt_cbc(&self, iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let pad = 16 - data.len() % 16;
        let mut padded = data.to_vec();
        padded.resize(data.len() + pad, pad as u8);
        let mut previous = *iv;
        let mut out = Vec::with_capacity(padded.len());
        for chunk in padded.as_chunks::<16>().0 {
            for (p, c) in previous.iter_mut().zip(chunk) {
                *p ^= c;
            }
            self.encrypt(&mut previous);
            out.extend_from_slice(&previous);
        }
        out
    }
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = vec![tag];
    if length < 0x80 {
        out.push(length as u8);
    } else {
        let bytes = length.to_be_bytes();
        let bytes = &bytes[bytes.iter().take_while(|b| **b == 0).count()..];
        out.push(0x80 | bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

/// The `ENCRYPTED PRIVATE KEY` PEM of a PKCS#8 key; `salt` and `iv` are fresh random bytes.
pub(crate) fn encrypt(
    pkcs8: &[u8],
    passphrase: &[u8],
    salt: [u8; 16],
    iv: [u8; 16],
) -> Option<String> {
    let mut key = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(ITERATIONS)?,
        &salt,
        passphrase,
        &mut key,
    );
    let encrypted = Aes256::new(&key).encrypt_cbc(&iv, pkcs8);
    let prf = der(0x30, &[&der(0x06, &[HMAC_SHA256]), &der(0x05, &[])]);
    let derivation = der(
        0x30,
        &[
            &der(0x04, &[&salt]),
            &der(0x02, &[&ITERATIONS.to_be_bytes()[2..]]),
            &prf,
        ],
    );
    let parameters = der(
        0x30,
        &[
            &der(0x30, &[&der(0x06, &[PBKDF2]), &derivation]),
            &der(0x30, &[&der(0x06, &[AES256_CBC]), &der(0x04, &[&iv])]),
        ],
    );
    let all = der(
        0x30,
        &[
            &der(0x30, &[&der(0x06, &[PBES2]), &parameters]),
            &der(0x04, &[&encrypted]),
        ],
    );
    let body = STANDARD.encode(all);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect();
    Some(format!(
        "-----BEGIN ENCRYPTED PRIVATE KEY-----\n{}\n-----END ENCRYPTED PRIVATE KEY-----\n",
        lines.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_cipher_matches_fips_197() {
        let key: [u8; 32] = std::array::from_fn(|i| i as u8);
        let mut block: [u8; 16] = std::array::from_fn(|i| 0x11 * i as u8);
        Aes256::new(&key).encrypt(&mut block);
        assert_eq!(
            block,
            [
                0x8e, 0xa2, 0xb7, 0xca, 0x51, 0x67, 0x45, 0xbf, 0xea, 0xfc, 0x49, 0x90, 0x4b, 0x49,
                0x60, 0x89
            ]
        );
    }
}
