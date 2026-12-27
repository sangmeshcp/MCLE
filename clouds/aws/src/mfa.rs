//! Virtual MFA devices: TOTP (RFC 6238, HMAC-SHA1, 30 s steps, 6 digits), shared by the `iam`
//! service that manages the devices and the `sts` service that accepts their codes.

use mcle_sdk::{Host, SandboxId, Store};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NS: &str = "aws-mfa-devices";

const STEP: i64 = 30;
/// Steps either side of the clock that a code is accepted in.
pub const SIGN_IN_WINDOW: i64 = 1;
pub const ENABLE_WINDOW: i64 = 2;
/// How far out of step a device may be for a resynchronisation to find it: one day.
pub const RESYNC_WINDOW: i64 = 2880;

/// A device. It deliberately has no `Debug`, so the seed cannot be printed.
#[derive(Clone, Serialize, Deserialize)]
pub struct Device {
    pub serial: String,
    pub path: String,
    pub seed: Vec<u8>,
    #[serde(default)]
    pub tags: Vec<Value>,
    /// The `UserId` the device is assigned to.
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub enable_date: Option<String>,
    /// Steps the device's clock is ahead of the emulator's.
    #[serde(default)]
    pub drift: i64,
}

fn store(host: &Host) -> Store<Device> {
    Store::new(host.state.clone(), NS)
}

fn key(account: &str, serial: &str) -> String {
    format!("{account}/{serial}")
}

pub fn get(host: &Host, sb: &SandboxId, account: &str, serial: &str) -> Option<Device> {
    store(host).get(sb, &key(account, serial))
}

pub fn put(host: &Host, sb: &SandboxId, account: &str, d: &Device) {
    let _ = store(host).put(sb, &key(account, &d.serial), d);
}

pub fn delete(host: &Host, sb: &SandboxId, account: &str, serial: &str) {
    store(host).delete(sb, &key(account, serial));
}

pub fn list(host: &Host, sb: &SandboxId, account: &str) -> Vec<Device> {
    store(host)
        .list(sb, &format!("{account}/"))
        .into_iter()
        .map(|(_, d)| d)
        .collect()
}

/// Whether `code` is a current one of the device `serial`, assigned to the user `user_id` of
/// `account`.
pub fn accepts(
    host: &Host,
    sb: &SandboxId,
    account: &str,
    serial: &str,
    code: &str,
    user_id: Option<&str>,
) -> bool {
    let now = host.clock.now().unix_timestamp();
    get(host, sb, account, serial)
        .filter(|d| d.user_id.is_some() && d.user_id.as_deref() == user_id)
        .is_some_and(|d| verify(&d, code, now))
}

/// RFC 4648 base32 without padding.
pub fn base32(data: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0);
    for &b in data {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[(buf >> bits) as usize & 31] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[(buf << (5 - bits)) as usize & 31] as char);
    }
    out
}

fn totp(seed: &[u8], step: i64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, seed);
    let tag = hmac::sign(&key, &(step as u64).to_be_bytes());
    let d = tag.as_ref();
    let at = usize::from(d[d.len() - 1] & 0xf);
    let n = u32::from_be_bytes([d[at] & 0x7f, d[at + 1], d[at + 2], d[at + 3]]);
    format!("{:06}", n % 1_000_000)
}

/// Whether `code` is the device's code at a step within `window` of `now` (Unix seconds).
pub fn verify(d: &Device, code: &str, now: i64) -> bool {
    let at = now.div_euclid(STEP) + d.drift;
    (at - SIGN_IN_WINDOW..=at + SIGN_IN_WINDOW).any(|s| totp(&d.seed, s) == code)
}

/// The drift at which `first` and `second` are consecutive codes, searched within `window` steps.
pub fn pair(d: &Device, first: &str, second: &str, now: i64, window: i64) -> Option<i64> {
    let at = now.div_euclid(STEP);
    // Nearest first, so that an accidental match far away is not preferred.
    (0..=window)
        .flat_map(|o| [o, -o])
        .find(|o| totp(&d.seed, at + o - 1) == first && totp(&d.seed, at + o) == second)
        .or_else(|| (totp(&d.seed, at) == first && totp(&d.seed, at + 1) == second).then_some(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_6238_vectors() {
        let seed = b"12345678901234567890";
        assert_eq!(totp(seed, 59 / 30), "287082");
        assert_eq!(totp(seed, 1_111_111_109 / 30), "081804");
        assert_eq!(totp(seed, 2_000_000_000 / 30), "279037");
    }

    #[test]
    fn base32_vectors() {
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(
            base32(b"12345678901234567890"),
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        );
    }
}
