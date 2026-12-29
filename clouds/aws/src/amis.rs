//! The public machine images MCLE pretends to have. EC2 describes them and SSM's public
//! parameters name them. Names follow the vendors' patterns; ids are made up, stable per region.

use mcle_sdk::{Host, Store};
use serde_json::{json, Value};

/// Where SSM publishes the latest Amazon Linux images.
pub const SSM_PATH: &str = "/aws/service/ami-amazon-linux-latest/";

const AMAZON: &str = "137112412989";
const CANONICAL: &str = "099720109477";
const WINDOWS: &str = "801119661308";

struct Image {
    name: &'static str,
    owner: &'static str,
    arm: bool,
    root: &'static str,
    size: u32,
    /// The names it goes by under [`SSM_PATH`].
    parameters: &'static [&'static str],
}

const fn image(
    owner: &'static str,
    name: &'static str,
    parameters: &'static [&'static str],
) -> Image {
    let arm = contains(name, "arm64");
    let windows = contains(name, "Windows");
    let ubuntu = contains(name, "ubuntu");
    Image {
        name,
        owner,
        arm,
        root: if windows || ubuntu {
            "/dev/sda1"
        } else {
            "/dev/xvda"
        },
        size: if windows { 30 } else { 8 },
        parameters,
    }
}

const fn contains(text: &str, part: &str) -> bool {
    let (t, p) = (text.as_bytes(), part.as_bytes());
    let mut at = 0;
    while at + p.len() <= t.len() {
        let mut i = 0;
        while i < p.len() && t[at + i] == p[i] {
            i += 1;
        }
        if i == p.len() {
            return true;
        }
        at += 1;
    }
    false
}

const IMAGES: &[Image] = &[
    image(
        AMAZON,
        "al2023-ami-2023.9.20260601.0-kernel-6.1-x86_64",
        &[
            "al2023-ami-kernel-default-x86_64",
            "al2023-ami-kernel-6.1-x86_64",
        ],
    ),
    image(
        AMAZON,
        "al2023-ami-2023.9.20260601.0-kernel-6.1-arm64",
        &[
            "al2023-ami-kernel-default-arm64",
            "al2023-ami-kernel-6.1-arm64",
        ],
    ),
    image(
        AMAZON,
        "amzn2-ami-hvm-2.0.20260601.0-x86_64-gp2",
        &["amzn2-ami-hvm-x86_64-gp2"],
    ),
    image(
        AMAZON,
        "amzn2-ami-hvm-2.0.20260601.0-arm64-gp2",
        &["amzn2-ami-hvm-arm64-gp2"],
    ),
    image(
        AMAZON,
        "amzn2-ami-kernel-5.10-hvm-2.0.20260601.0-x86_64-gp2",
        &["amzn2-ami-kernel-5.10-hvm-x86_64-gp2"],
    ),
    image(
        CANONICAL,
        "ubuntu/images/hvm-ssd/ubuntu-focal-20.04-amd64-server-20260601",
        &[],
    ),
    image(
        CANONICAL,
        "ubuntu/images/hvm-ssd/ubuntu-focal-20.04-arm64-server-20260601",
        &[],
    ),
    image(
        CANONICAL,
        "ubuntu/images/hvm-ssd/ubuntu-jammy-22.04-amd64-server-20260601",
        &[],
    ),
    image(
        CANONICAL,
        "ubuntu/images/hvm-ssd/ubuntu-jammy-22.04-arm64-server-20260601",
        &[],
    ),
    image(
        CANONICAL,
        "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-server-20260601",
        &[],
    ),
    image(
        CANONICAL,
        "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-arm64-server-20260601",
        &[],
    ),
    image(
        WINDOWS,
        "Windows_Server-2019-English-Full-Base-2026.06.10",
        &[],
    ),
    image(
        WINDOWS,
        "Windows_Server-2022-English-Full-Base-2026.06.10",
        &[],
    ),
    image(
        WINDOWS,
        "Windows_Server-2025-English-Full-Base-2026.06.10",
        &[],
    ),
];

/// A hex string of `len` characters that depends only on `seed`.
fn hex(seed: &str, len: usize) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, seed.as_bytes());
    let mut out: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    out.truncate(len);
    out
}

fn id(region: &str, name: &str) -> String {
    format!("ami-0{}", hex(&format!("{region}/{name}"), 16))
}

fn record(region: &str, i: &Image) -> Value {
    let id = id(region, i.name);
    let windows = i.owner == WINDOWS;
    let mut v = json!({
        "ImageId": id, "Name": i.name, "Description": i.name, "OwnerId": i.owner,
        "ImageLocation": format!("{}/{}", i.owner, i.name), "State": "available",
        "Public": true, "Architecture": if i.arm { "arm64" } else { "x86_64" },
        "ImageType": "machine", "RootDeviceType": "ebs", "RootDeviceName": i.root,
        "VirtualizationType": "hvm", "Hypervisor": "xen", "EnaSupport": true,
        "SriovNetSupport": "simple", "CreationDate": "2026-06-10T00:00:00.000Z",
        "PlatformDetails": if windows { "Windows" } else { "Linux/UNIX" },
        "UsageOperation": if windows { "RunInstances:0002" } else { "RunInstances" },
        "BlockDeviceMappings": [{"DeviceName": i.root, "Ebs": {
            "SnapshotId": format!("snap-0{}", hex(&id, 16)), "VolumeSize": i.size,
            "VolumeType": "gp3", "DeleteOnTermination": true, "Encrypted": false,
        }}],
        "Tags": [],
    });
    if windows {
        v["Platform"] = json!("windows");
    }
    if i.owner != CANONICAL {
        v["ImageOwnerAlias"] = json!("amazon");
    }
    v
}

pub fn public_images(region: &str) -> Vec<Value> {
    IMAGES.iter().map(|i| record(region, i)).collect()
}

/// The images SSM publishes: parameter name below [`SSM_PATH`] and image id.
pub fn parameters(region: &str) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&str, String)> = IMAGES
        .iter()
        .flat_map(|i| i.parameters.iter().map(|p| (*p, id(region, i.name))))
        .collect();
    out.sort();
    out
}

/// The images an account has registered, by id, under `{account}/{region}/`.
pub fn store(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), "ec2-images")
}
