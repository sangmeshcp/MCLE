//! The server side of Cognito's SRP-6a variant (`USER_SRP_AUTH`), as the Amplify libraries
//! compute it: the 3072-bit group of RFC 5054, g = 2, SHA-256, hex values padded as signed
//! big integers and an HKDF keyed by the scrambling parameter.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use crypto_bigint::modular::{FixedMontyForm, FixedMontyParams};
use crypto_bigint::{Odd, U3072};
use mcle_engine_directory::SrpVerifier;
use ring::rand::{self, SystemRandom};
use ring::{digest, hmac};

const N_HEX: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74",
    "020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437",
    "4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05",
    "98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB",
    "9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B",
    "E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF695581718",
    "3995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33",
    "A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7",
    "ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864",
    "D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E2",
    "08E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF"
);
const BYTES: usize = 384;
const DERIVE_INFO: &[u8] = b"Caldera Derived Key\x01";

fn modulus() -> U3072 {
    U3072::from_be_hex(N_HEX)
}

fn params() -> Option<FixedMontyParams<{ U3072::LIMBS }>> {
    let n: Option<Odd<U3072>> = Odd::new(modulus()).into();
    n.map(FixedMontyParams::new_vartime)
}

/// `value` as a big-endian integer no longer than the group.
fn int(value: &[u8]) -> Option<U3072> {
    let start = value.iter().position(|b| *b != 0).unwrap_or(value.len());
    let value = &value[start..];
    if value.len() > BYTES {
        return None;
    }
    let mut out = [0u8; BYTES];
    out[BYTES - value.len()..].copy_from_slice(value);
    Some(U3072::from_be_slice(&out))
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() > 2 * BYTES + 2 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let s = if s.len() % 2 == 1 {
        format!("0{s}")
    } else {
        s.to_string()
    };
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The bytes a client hashes for an integer: minimal, with a zero byte when the top bit is set.
fn pad(value: &[u8]) -> Vec<u8> {
    let start = value
        .iter()
        .position(|b| *b != 0)
        .unwrap_or(value.len().saturating_sub(1));
    let value = &value[start..];
    let mut out = Vec::with_capacity(value.len() + 1);
    if value.first().is_some_and(|b| b & 0x80 != 0) {
        out.push(0);
    }
    out.extend_from_slice(value);
    out
}

fn sha(parts: &[&[u8]]) -> Vec<u8> {
    let mut ctx = digest::Context::new(&digest::SHA256);
    parts.iter().for_each(|p| ctx.update(p));
    ctx.finish().as_ref().to_vec()
}

fn x(pool_name: &str, username: &str, password: &str, salt: &[u8]) -> Option<U3072> {
    let identity = sha(&[format!("{pool_name}{username}:{password}").as_bytes()]);
    int(&sha(&[&pad(salt), &identity]))
}

fn power(base: &U3072, exp: &U3072, p: &FixedMontyParams<{ U3072::LIMBS }>) -> U3072 {
    FixedMontyForm::new(base, p).pow(exp).retrieve()
}

fn random<T: rand::RandomlyConstructable>() -> Option<T> {
    Some(rand::generate(&SystemRandom::new()).ok()?.expose())
}

/// What the engine keeps for `password`. `pool_name` is the part of the pool id after `_`.
pub fn verifier(pool_name: &str, username: &str, password: &str) -> Option<SrpVerifier> {
    let salt = random::<[u8; 16]>()?;
    let p = params()?;
    let v = power(
        &U3072::from_u8(2),
        &x(pool_name, username, password, &salt)?,
        &p,
    );
    Some(SrpVerifier {
        salt: hex(&salt),
        verifier: hex(v.to_be_bytes().as_ref()),
    })
}

/// The server's half of one exchange.
pub struct Challenge {
    /// `SRP_B`, hex.
    pub public: String,
    /// The premaster secret, hex; kept until the client proves it knows it too.
    pub shared: String,
    /// `u`, hex.
    pub scramble: String,
}

/// `None` for an `SRP_A` the protocol forbids (zero modulo N, or not a number).
pub fn challenge(verifier: &SrpVerifier, client_public: &str) -> Option<Challenge> {
    let p = params()?;
    let n = modulus();
    let a_bytes = unhex(client_public)?;
    let a = int(&a_bytes)?.wrapping_rem_vartime(&n);
    if a == U3072::ZERO {
        return None;
    }
    let v = int(&unhex(&verifier.verifier)?)?;
    let k = int(&sha(&[&pad(n.to_be_bytes().as_ref()), &pad(&[2])]))?;
    let b = int(&random::<[u8; 128]>()?)?;
    let public = (FixedMontyForm::new(&k, &p) * FixedMontyForm::new(&v, &p)
        + FixedMontyForm::new(&U3072::from_u8(2), &p).pow(&b))
    .retrieve();
    let public_pad = pad(public.to_be_bytes().as_ref());
    let u_bytes = sha(&[&pad(&a_bytes), &public_pad]);
    let u = int(&u_bytes)?;
    if u == U3072::ZERO || public == U3072::ZERO {
        return None;
    }
    let base = FixedMontyForm::new(&a, &p) * FixedMontyForm::new(&v, &p).pow(&u);
    let shared = base.pow(&b).retrieve();
    Some(Challenge {
        public: hex(&public_pad),
        shared: hex(shared.to_be_bytes().as_ref()),
        scramble: hex(&u_bytes),
    })
}

/// The signature the client sends for `PASSWORD_VERIFIER`.
pub fn signature(
    shared: &str,
    scramble: &str,
    pool_name: &str,
    user_id: &str,
    secret_block: &[u8],
    timestamp: &str,
) -> Option<String> {
    let sign = |key: &[u8], data: &[u8]| {
        hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
            .as_ref()
            .to_vec()
    };
    let prk = sign(&pad(&unhex(scramble)?), &pad(&unhex(shared)?));
    let key = &sign(&prk, DERIVE_INFO)[..16];
    let message = [
        pool_name.as_bytes(),
        user_id.as_bytes(),
        secret_block,
        timestamp.as_bytes(),
    ]
    .concat();
    Some(STANDARD.encode(sign(key, &message)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn rejects_client_values_that_are_zero_modulo_n() {
        let v = verifier("pool", "user", &hex(&random::<[u8; 16]>().unwrap())).unwrap();
        let double: String = {
            let n = unhex(N_HEX).unwrap();
            let mut carry = 0;
            let mut out: Vec<u8> = n
                .iter()
                .rev()
                .map(|b| {
                    let x = u16::from(*b) * 2 + carry;
                    carry = x >> 8;
                    x as u8
                })
                .collect();
            out.push(carry as u8);
            out.reverse();
            hex(&out)
        };
        for bad in ["0", "000000", N_HEX, double.as_str(), "zz", ""] {
            assert!(challenge(&v, bad).is_none(), "{bad}");
        }
        assert!(challenge(&v, "1234").is_some());
    }
}
