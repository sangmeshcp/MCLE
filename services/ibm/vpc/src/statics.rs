//! Catalogue data VPC serves read-only: regions, zones, images and profiles.

use crate::{page, Req};
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::catalog::REGIONS;
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Value};

/// `(name, os name, display name, family, version, architecture)`.
const IMAGES: [(&str, &str, &str, &str, &str, &str); 8] = [
    (
        "ibm-ubuntu-24-04-minimal-amd64-1",
        "ubuntu-24-04-amd64",
        "Ubuntu Linux 24.04 LTS Noble Numbat Minimal Install (amd64)",
        "Ubuntu Linux",
        "24.04 LTS Noble Numbat Minimal Install",
        "amd64",
    ),
    (
        "ibm-ubuntu-22-04-minimal-amd64-1",
        "ubuntu-22-04-amd64",
        "Ubuntu Linux 22.04 LTS Jammy Jellyfish Minimal Install (amd64)",
        "Ubuntu Linux",
        "22.04 LTS Jammy Jellyfish Minimal Install",
        "amd64",
    ),
    (
        "ibm-ubuntu-24-04-minimal-s390x-1",
        "ubuntu-24-04-s390x",
        "Ubuntu Linux 24.04 LTS Noble Numbat Minimal Install (s390x)",
        "Ubuntu Linux",
        "24.04 LTS Noble Numbat Minimal Install",
        "s390x",
    ),
    (
        "ibm-debian-12-amd64-1",
        "debian-12-amd64",
        "Debian GNU/Linux 12.x Bookworm/Stable - Minimal Install (amd64)",
        "Debian GNU/Linux",
        "12.x Bookworm/Stable - Minimal Install",
        "amd64",
    ),
    (
        "ibm-centos-stream-9-amd64-1",
        "centos-stream-9-amd64",
        "CentOS Stream 9 - Minimal Install (amd64)",
        "CentOS Stream",
        "9 - Minimal Install",
        "amd64",
    ),
    (
        "ibm-redhat-9-4-minimal-amd64-1",
        "red-9-amd64",
        "Red Hat Enterprise Linux 9.x - Minimal Install (amd64)",
        "Red Hat Enterprise Linux",
        "9.x - Minimal Install",
        "amd64",
    ),
    (
        "ibm-rocky-linux-9-amd64-1",
        "rocky-linux-9-amd64",
        "Rocky Linux 9.x - Minimal Install (amd64)",
        "Rocky Linux",
        "9.x - Minimal Install",
        "amd64",
    ),
    (
        "ibm-windows-server-2022-full-standard-amd64-1",
        "windows-2022-amd64",
        "Windows Server 2022 Standard Edition (amd64)",
        "Windows Server",
        "2022 Standard Edition",
        "amd64",
    ),
];

/// `(name, family, vcpus, memory GB, bandwidth Mbps)`.
const PROFILES: [(&str, &str, u64, u64, u64); 8] = [
    ("bx2-2x8", "balanced", 2, 8, 4000),
    ("bx2-4x16", "balanced", 4, 16, 8000),
    ("bx2-8x32", "balanced", 8, 32, 16000),
    ("cx2-2x4", "compute", 2, 4, 4000),
    ("cx2-4x8", "compute", 4, 8, 8000),
    ("mx2-2x16", "memory", 2, 16, 4000),
    ("bz2-2x8", "balanced", 2, 8, 4000),
    ("bxf-2x8", "balanced", 2, 8, 4000),
];

pub(crate) const VOLUME_PROFILES: [(&str, &str); 6] = [
    ("general-purpose", "tiered"),
    ("5iops-tier", "tiered"),
    ("10iops-tier", "tiered"),
    ("custom", "custom"),
    ("sdp", "defined_performance"),
    ("tier-3iops", "tiered"),
];

const LB_PROFILES: [(&str, &str); 3] = [
    ("dynamic", "application"),
    ("network-fixed", "network"),
    ("network-private-path", "private_path"),
];

fn filtered(r: &Req, items: Vec<Value>) -> Vec<Value> {
    items
        .into_iter()
        .filter(|v| r.input.query("name").is_none_or(|n| v["name"] == n))
        .collect()
}

pub(crate) fn regions(r: &Req) -> OpOutput {
    let items = REGIONS
        .iter()
        .map(|n| {
            json!({"name": n, "endpoint": format!("https://{n}.iaas.cloud.ibm.com"),
            "href": format!("{}/regions/{n}", r.base()), "status": "available"})
        })
        .collect();
    page(r, "regions", items)
}

pub(crate) fn zones(r: &Req, region: &str) -> Result<OpOutput, CloudError> {
    if !REGIONS.contains(&region) {
        return Err(not_found("Region", region));
    }
    let items = (1..=3)
        .map(|i| {
            let mut z = r.zone(&format!("{region}-{i}"));
            z["status"] = json!("available");
            z["region"] = json!({"name": region, "href": format!("{}/regions/{region}", r.base())});
            z["universal_name"] = json!(format!("{region}-{i}"));
            z
        })
        .collect();
    Ok(page(r, "zones", items))
}

fn image_id(i: usize) -> String {
    format!("r006-{:08x}-0000-4000-8000-{:012x}", 0x1a6e_0000 + i, i + 1)
}

fn image_entry(r: &Req, i: usize) -> Value {
    let (name, os, display, family, version, arch) = IMAGES[i];
    let id = image_id(i);
    json!({
        "id": id, "name": name, "resource_type": "image", "status": "available", "visibility": "public",
        "crn": format!("crn:v1:bluemix:public:is:{}:a/811f8abfbd32425597dc7ba40da98fa6::image:{id}", r.region),
        "href": format!("{}/images/{id}", r.base()),
        "created_at": "2024-01-01T00:00:00Z", "encryption": "none", "minimum_provisioned_size": 100,
        "file": {"size": 1}, "status_reasons": [], "lifecycle_state": "available", "user_data_format": "cloud_init",
        "catalog_offering": {"managed": false},
        "operating_system": {"name": os, "display_name": display, "family": family, "vendor": family.split(' ').next(),
            "version": version, "architecture": arch, "dedicated_host_only": false, "allow_user_image_creation": true,
            "user_data_format": "cloud_init", "href": format!("{}/operating_systems/{os}", r.base())},
    })
}

pub(crate) fn images(r: &Req) -> OpOutput {
    let items = (0..IMAGES.len()).map(|i| image_entry(r, i)).collect();
    page(r, "images", filtered(r, items))
}

pub(crate) fn image(r: &Req, id: &str) -> Result<OpOutput, CloudError> {
    find_image(r, id)
        .map(OpOutput::json)
        .ok_or_else(|| not_found("Image", id))
}

pub(crate) fn find_image(r: &Req, id: &str) -> Option<Value> {
    (0..IMAGES.len())
        .find(|i| image_id(*i) == id || IMAGES[*i].0 == id)
        .map(|i| image_entry(r, i))
}

fn fixed(v: u64) -> Value {
    json!({"type": "fixed", "value": v})
}

pub(crate) fn profile(r: &Req, name: &str) -> Option<Value> {
    let (name, family, cpus, mem, bw) = *PROFILES.iter().find(|p| p.0 == name)?;
    Some(json!({
        "name": name, "family": family, "href": format!("{}/instance/profiles/{name}", r.base()),
        "resource_type": "instance_profile", "status": "current",
        "vcpu_count": fixed(cpus), "memory": fixed(mem), "bandwidth": fixed(bw),
        "network_bandwidth_mode": {"type": "fixed", "value": "auto"},
        "vcpu_architecture": {"type": "fixed", "value": "amd64"}, "vcpu_manufacturer": {"type": "fixed", "value": "intel"},
        "os_architecture": {"default": "amd64", "type": "enum", "values": ["amd64"]},
        "disks": [], "network_interface_count": {"type": "range", "min": 1, "max": 5},
        "network_attachment_count": {"type": "range", "min": 1, "max": 5},
        "total_volume_bandwidth": {"type": "range", "default": bw / 4, "min": 500, "max": bw, "step": 1},
        "port_speed": {"type": "fixed", "value": 16000}, "numa_count": {"type": "fixed", "value": 1},
        "secure_boot_modes": {"default": false, "type": "enum", "values": [false, true]},
        "confidential_compute_modes": {"default": "disabled", "type": "enum", "values": ["disabled"]},
        "supported_cluster_network_profiles": [], "volume_bandwidth_qos_modes": {"default": "pooled", "type": "enum", "values": ["pooled"]},
    }))
}

pub(crate) fn instance_profiles(r: &Req) -> OpOutput {
    let items = PROFILES.iter().filter_map(|p| profile(r, p.0)).collect();
    page(r, "profiles", items)
}

pub(crate) fn instance_profile(r: &Req, name: &str) -> Result<OpOutput, CloudError> {
    profile(r, name)
        .map(OpOutput::json)
        .ok_or_else(|| not_found("Instance profile", name))
}

pub(crate) fn volume_profile(r: &Req, name: &str) -> Option<Value> {
    VOLUME_PROFILES.iter().find(|p| p.0 == name).map(|(n, f)| {
        json!({"name": n, "family": f, "href": format!("{}/volume/profiles/{n}", r.base())})
    })
}

pub(crate) fn volume_profiles(r: &Req) -> OpOutput {
    let items = VOLUME_PROFILES
        .iter()
        .filter_map(|p| volume_profile(r, p.0))
        .collect();
    page(r, "profiles", items)
}

pub(crate) fn lb_profile(r: &Req, name: &str) -> Option<Value> {
    LB_PROFILES.iter().find(|p| p.0 == name).map(|(n, f)| {
        json!({"name": n, "family": f, "href": format!("{}/load_balancer/profiles/{n}", r.base())})
    })
}

pub(crate) fn lb_profiles(r: &Req) -> OpOutput {
    let items = LB_PROFILES
        .iter()
        .filter_map(|p| lb_profile(r, p.0))
        .map(|mut p| {
            let net = p["family"] != "application";
            p["route_mode_supported"] = json!({"type": "fixed", "value": net});
            p["udp_supported"] = json!({"type": "fixed", "value": net});
            p["logging_supported"] = json!({"type": "fixed", "value": ["datapath"]});
            p["security_groups_supported"] = json!({"type": "fixed", "value": true});
            p["instance_groups_supported"] = json!({"type": "fixed", "value": !net});
            p
        })
        .collect();
    page(r, "profiles", items)
}
