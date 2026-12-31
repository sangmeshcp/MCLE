//! What the clouds' optional request signature checks (`MCLE_VERIFY_SIGNATURES=1`) share.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::{digest, hmac};
use std::sync::OnceLock;

/// Carries the request target as the client sent it, before an adapter rewrites the path.
pub const TARGET_HEADER: &str = "x-mcle-signed-target";

/// Marks a request the emulator replays with a client's credential on another target, where
/// the client's signature cannot hold.
pub const REPLAY_HEADER: &str = "x-mcle-replay";

pub fn enabled() -> bool {
    std::env::var_os("MCLE_VERIFY_SIGNATURES").is_some_and(|v| v == "1")
}

/// The value [`REPLAY_HEADER`] must carry: random, and known only to this process.
pub fn replay_marker() -> &'static str {
    static MARKER: OnceLock<String> = OnceLock::new();
    MARKER.get_or_init(|| {
        let mut bytes = [0u8; 24];
        // Without randomness no request is taken for a replay.
        match SystemRandom::new().fill(&mut bytes) {
            Ok(()) => URL_SAFE_NO_PAD.encode(bytes),
            Err(_) => String::new(),
        }
    })
}

pub fn is_replay(headers: &[(String, String)]) -> bool {
    let marker = replay_marker();
    !marker.is_empty()
        && headers
            .iter()
            .any(|(k, v)| k == REPLAY_HEADER && v == marker)
}

/// Replaces any [`TARGET_HEADER`] the client sent with `path?query`, on a signed request
/// while signatures are checked.
pub fn keep_target(headers: &mut Vec<(String, String)>, path: &str, query: &str) {
    headers.retain(|(k, _)| k != TARGET_HEADER);
    if !enabled() {
        return;
    }
    let signed = headers.iter().any(|(k, _)| k == "authorization")
        || query.split('&').any(|p| {
            p.split_once('=')
                .is_some_and(|(k, _)| k == "sig" || k == "X-Amz-Signature")
        });
    if signed {
        let target = if query.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{query}")
        };
        headers.push((TARGET_HEADER.into(), target));
    }
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
        .as_ref()
        .to_vec()
}

/// Whether `signature` is the HMAC-SHA256 of `data`, compared in constant time.
pub fn hmac_matches(key: &[u8], data: &[u8], signature: &[u8]) -> bool {
    hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, key), data, signature).is_ok()
}

pub fn sha256(data: &[u8]) -> Vec<u8> {
    digest::digest(&digest::SHA256, data).as_ref().to_vec()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The `kid` in a JWT's header.
pub fn jwt_kid(token: &str) -> Option<String> {
    let header = URL_SAFE_NO_PAD.decode(token.split('.').next()?).ok()?;
    let header: serde_json::Value = serde_json::from_slice(&header).ok()?;
    header["kid"].as_str().map(str::to_string)
}
