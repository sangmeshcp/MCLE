//! What the application and job services of the clouds share: one plain container, sizes
//! written the way they are in their APIs, and names for hosts.

use crate::ContainerDef;
use mcle_sdk::traits::{ContainerSpec, ImageRef, Limits};
use std::collections::BTreeMap;

/// An essential container with no more than an image, a command, variables and limits.
pub fn container(
    name: &str,
    image: ImageRef,
    entrypoint: Vec<String>,
    command: Vec<String>,
    env: BTreeMap<String, String>,
    limits: Limits,
) -> ContainerDef {
    ContainerDef {
        name: name.to_string(),
        spec: ContainerSpec {
            image,
            entrypoint,
            command,
            env,
            limits,
            ..Default::default()
        },
        essential: true,
        user: None,
        mounts: Vec::new(),
    }
}

/// Limits from bytes of memory and CPUs; 0 leaves the engine's own.
pub fn limits(memory: u64, cpus: f64) -> Limits {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    Limits {
        memory_mb: match memory {
            0 => 0,
            m => u32::try_from((m >> 20).clamp(6, 1 << 20)).unwrap_or(u32::MAX),
        },
        cpus: if cpus > 0.0 {
            (cpus.ceil() as u32).min(cores)
        } else {
            0
        },
        pids: 4096,
    }
}

/// A size such as `512Mi`, `0.5Gi` or `2G` in bytes.
pub fn bytes(size: &str) -> Option<u64> {
    let at = size
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(size.len());
    let (number, unit) = size.split_at(at);
    let unit: u64 = match unit {
        "" => 1,
        "k" | "K" | "KB" => 1000,
        "Ki" => 1 << 10,
        "M" | "MB" => 1_000_000,
        "Mi" => 1 << 20,
        "G" | "GB" => 1_000_000_000,
        "Gi" => 1 << 30,
        _ => return None,
    };
    let number: f64 = number.parse().ok()?;
    Some((number * unit as f64) as u64)
}

/// CPUs as a number or in thousandths (`500m`).
pub fn cpus(value: &str) -> Option<f64> {
    match value.strip_suffix('m') {
        Some(milli) => milli.parse::<f64>().ok().map(|m| m / 1000.0),
        None => value.parse().ok(),
    }
}

/// A short label that stays the same for `of`, for a hostname.
pub fn label(of: &str) -> String {
    // FNV-1a: stable across runs, and nothing depends on it being hard to guess.
    let hash = of.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{:010x}", hash & 0xff_ffff_ffff)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes() {
        assert_eq!(super::bytes("512Mi"), Some(512 << 20));
        assert_eq!(super::bytes("0.5Gi"), Some(1 << 29));
        assert_eq!(super::bytes("2G"), Some(2_000_000_000));
        assert_eq!(super::bytes("x"), None);
        assert_eq!(super::cpus("500m"), Some(0.5));
        assert_eq!(super::label("a"), super::label("a"));
    }
}
