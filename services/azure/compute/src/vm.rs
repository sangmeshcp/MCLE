//! What a virtual machine write must satisfy, and what it changes around it.

use crate::disks::{self, invalid_reference, NewDisk};
use crate::sizes::max_data_disks;
use mcle_cloud_azure::shaper::GENERIC_RESOURCE;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{CloudError, Host, SandboxId};
use serde_json::{json, Value};

pub const VM: &str = "virtual_machine";

/// `/subscriptions/{s}/resourceGroups/{rg}` of an ARM id.
pub fn resource_group(id: &str) -> String {
    id.split('/').take(5).collect::<Vec<_>>().join("/")
}

pub fn name_of(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or_default()
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

pub fn invalid_parameter(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("InvalidParameter")
}

fn not_allowed(msg: impl Into<String>) -> CloudError {
    CloudError::conflict(msg).with_code("OperationNotAllowed")
}

fn location_of(v: &Value) -> String {
    v["location"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .replace(' ', "")
}

pub fn nic_ids(vm: &Value) -> Vec<(String, bool)> {
    items(&vm["properties"]["networkProfile"]["networkInterfaces"])
        .filter_map(|n| {
            let delete = n["properties"]["deleteOption"] == json!("Delete")
                || n["deleteOption"] == json!("Delete");
            n["id"].as_str().map(|id| (id.to_string(), delete))
        })
        .collect()
}

fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// Data disks the machine keeps: `toBeDetached` asks for one to be let go.
pub fn data_disks(vm: &Value) -> Vec<&Value> {
    items(&vm["properties"]["storageProfile"]["dataDisks"])
        .filter(|d| d["toBeDetached"] != json!(true))
        .collect()
}

fn data_disk_id(group: &str, d: &Value) -> Option<String> {
    d["managedDisk"]["id"]
        .as_str()
        .map(String::from)
        .or_else(|| {
            d["name"]
                .as_str()
                .map(|n| format!("{group}/providers/Microsoft.Compute/disks/{n}"))
        })
}

/// Ids of every managed disk a stored virtual machine holds, with its delete option.
pub fn held_disks(vm: &Value) -> Vec<(String, bool)> {
    let os = &vm["properties"]["storageProfile"]["osDisk"];
    let os = os["managedDisk"]["id"]
        .as_str()
        .map(|id| (id.to_string(), os["deleteOption"] == json!("Delete")));
    let data = data_disks(vm).into_iter().filter_map(|d| {
        d["managedDisk"]["id"]
            .as_str()
            .map(|id| (id.to_string(), d["deleteOption"] == json!("Delete")))
    });
    os.into_iter().chain(data).collect()
}

fn check_free(
    engine: &CrudEngine,
    sb: &SandboxId,
    disk: &str,
    vm: &str,
    location: &str,
) -> Result<(), CloudError> {
    let rec = disks::get(engine, sb, disk).ok_or_else(|| invalid_reference(disk, vm))?;
    if location_of(&rec.body) != location {
        return Err(invalid_reference(disk, vm));
    }
    match disks::owner(&rec.body) {
        Some(o) if !same(o, vm) => Err(CloudError::conflict(format!(
            "Disk '{disk}' cannot be attached as the disk is already owned by VM '{o}'."
        ))
        .with_code("ConflictingUserInput")),
        _ => Ok(()),
    }
}

/// Refuse a create or update the real service would refuse, before anything is stored.
pub fn validate(
    engine: &CrudEngine,
    sb: &SandboxId,
    id: &str,
    previous: Option<&Value>,
    next: &Value,
    power: &str,
) -> Result<(), CloudError> {
    let p = &next["properties"];
    let location = location_of(next);
    let group = resource_group(id);
    let size = p["hardwareProfile"]["vmSize"].as_str();
    if let Some(size) = size {
        if !(size.starts_with("Standard_") || size.starts_with("Basic_")) {
            return Err(invalid_parameter(format!(
                "The value {size} provided for the VM size is not valid."
            )));
        }
    }
    if let Some(old) = previous {
        for path in [
            "/properties/osProfile/computerName",
            "/properties/osProfile/adminUsername",
            "/properties/storageProfile/osDisk/name",
            "/properties/storageProfile/osDisk/managedDisk/id",
            "/properties/storageProfile/imageReference/sku",
            "/properties/storageProfile/imageReference/id",
        ] {
            if let (Some(a), Some(b)) = (
                old.pointer(path).and_then(Value::as_str),
                next.pointer(path).and_then(Value::as_str),
            ) {
                if !same(a, b) {
                    let field = path.trim_start_matches("/properties/").replace('/', ".");
                    return Err(CloudError::conflict(format!(
                        "Changing property '{field}' is not allowed."
                    ))
                    .with_code("PropertyChangeNotAllowed"));
                }
            }
        }
        if location_of(old) != location && !location.is_empty() {
            return Err(
                CloudError::conflict("Changing property 'location' is not allowed.")
                    .with_code("PropertyChangeNotAllowed"),
            );
        }
    }

    let nics = nic_ids(next);
    for (nic, _) in &nics {
        let rec = engine
            .get(sb, GENERIC_RESOURCE, &nic.to_ascii_lowercase())
            .filter(|r| {
                r.body["type"]
                    .as_str()
                    .is_some_and(|t| same(t, "Microsoft.Network/networkInterfaces"))
                    && location_of(&r.body) == location
            })
            .ok_or_else(|| invalid_reference(nic, id))?;
        if let Some(owner) = rec.body["properties"]["virtualMachine"]["id"].as_str() {
            if !same(owner, id) {
                return Err(CloudError::invalid(format!(
                    "Network interface {nic} is already attached to virtual machine {owner}."
                ))
                .with_code("NicInUse"));
            }
        }
    }
    if let Some(old) = previous {
        let mut was: Vec<String> = nic_ids(old)
            .into_iter()
            .map(|(i, _)| i.to_ascii_lowercase())
            .collect();
        let mut now: Vec<String> = nics.iter().map(|(i, _)| i.to_ascii_lowercase()).collect();
        was.sort();
        now.sort();
        if !next["properties"]["networkProfile"].is_null() && was != now && power != "deallocated" {
            return Err(CloudError::conflict(
                "Secondary network interfaces cannot be added or removed while the virtual \
                 machine is running. Deallocate it first.",
            )
            .with_code("AddingOrRemovingNetworkInterfacesOnARunningVirtualMachineNotSupported"));
        }
    }

    let image = p["storageProfile"]["imageReference"]["id"].as_str();
    if let Some(image) = image.filter(|_| previous.is_none()) {
        let key = image.to_ascii_lowercase();
        // Shared and community gallery ids belong to another tenant and cannot be looked up.
        if key.starts_with("/subscriptions/") && engine.get(sb, GENERIC_RESOURCE, &key).is_none() {
            return Err(
                invalid_parameter(format!("The image '{image}' was not found."))
                    .with_code("InvalidParameter"),
            );
        }
    }

    let os = &p["storageProfile"]["osDisk"];
    if previous.is_none() {
        match os["createOption"].as_str() {
            Some("Attach") => {
                let disk = os["managedDisk"]["id"].as_str().ok_or_else(|| {
                    invalid_parameter("Required parameter 'osDisk.managedDisk.id' is missing.")
                })?;
                check_free(engine, sb, disk, id, &location)?;
            }
            _ => {
                if let Some(n) = os["name"].as_str() {
                    let disk = format!("{group}/providers/Microsoft.Compute/disks/{n}");
                    if disks::get(engine, sb, &disk).is_some() {
                        return Err(CloudError::conflict(format!("Disk {n} already exists."))
                            .with_code("ConflictingUserInput"));
                    }
                }
            }
        }
    }

    let held: Vec<String> = previous
        .map(|o| {
            held_disks(o)
                .into_iter()
                .map(|(i, _)| i.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let data = data_disks(next);
    let mut luns = Vec::new();
    for d in &data {
        let lun = d["lun"]
            .as_u64()
            .ok_or_else(|| invalid_parameter("Required parameter 'dataDisks.lun' is missing."))?;
        if luns.contains(&lun) {
            return Err(invalid_parameter(format!(
                "A data disk with LUN {lun} already exists."
            )));
        }
        luns.push(lun);
        let disk = data_disk_id(&group, d);
        let known = disk
            .as_ref()
            .is_some_and(|i| held.contains(&i.to_ascii_lowercase()));
        match d["createOption"].as_str() {
            _ if known => {}
            Some("Attach") => {
                let disk = d["managedDisk"]["id"].as_str().ok_or_else(|| {
                    invalid_parameter("Required parameter 'dataDisks.managedDisk.id' is missing.")
                })?;
                check_free(engine, sb, disk, id, &location)?;
            }
            Some("Empty") | Some("FromImage") => {
                if d["createOption"] == json!("Empty") && d["diskSizeGB"].as_u64().is_none() {
                    return Err(invalid_parameter(
                        "Required parameter 'dataDisks.diskSizeGB' is missing.",
                    ));
                }
                if let Some(disk) = disk {
                    if disks::get(engine, sb, &disk).is_some() {
                        return Err(CloudError::conflict(format!(
                            "Disk {} already exists.",
                            name_of(&disk)
                        ))
                        .with_code("ConflictingUserInput"));
                    }
                }
            }
            _ => {
                return Err(invalid_parameter(
                    "The value of parameter 'dataDisks.createOption' is not allowed.",
                ))
            }
        }
    }
    let size = size
        .or_else(|| previous.and_then(|o| o["properties"]["hardwareProfile"]["vmSize"].as_str()));
    if let Some(max) = size.and_then(max_data_disks) {
        if data.len() > max as usize {
            return Err(not_allowed(format!(
                "The maximum number of data disks allowed to be attached to a VM of this size is \
                 {max}."
            )));
        }
    }
    Ok(())
}

/// Fill in what Azure computes, create the disks the machine asks for, and link and unlink its
/// disks and network interfaces.
pub fn shape(
    host: &Host,
    engine: &CrudEngine,
    sb: &SandboxId,
    id: &str,
    previous: Option<&Value>,
    power: &str,
) -> Result<Option<Value>, CloudError> {
    let Some(rec) = engine.get(sb, VM, &id.to_ascii_lowercase()) else {
        return Ok(None);
    };
    let name = name_of(id).to_string();
    let group = resource_group(id);
    let mut body = rec.body.clone();
    let location = body["location"].clone();
    let vm_id = body["id"].as_str().unwrap_or(id).to_string();
    let was = |path: &str| previous.and_then(|p| p.pointer(path)).cloned();
    let created = rec
        .created
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    let p = &mut body["properties"];
    if let Some(o) = p.as_object_mut() {
        if o.get("additionalCapabilities").is_some_and(is_empty) {
            o.remove("additionalCapabilities");
        }
    }
    if let Some(os) = p["osProfile"].as_object_mut() {
        os.remove("adminPassword");
        os.remove("customData");
    }
    // An update that leaves the disks or interfaces out keeps them.
    for (parent, key) in [
        ("storageProfile", "dataDisks"),
        ("storageProfile", "osDisk"),
        ("storageProfile", "imageReference"),
        ("networkProfile", "networkInterfaces"),
    ] {
        if p[parent][key].is_null() {
            if let Some(old) = was(&format!("/properties/{parent}/{key}")) {
                p[parent][key] = old;
            }
        }
    }
    p["vmId"] = was("/properties/vmId").unwrap_or_else(|| json!(host.ids.uuid().to_string()));
    p["timeCreated"] = json!(created);

    let linux = !p["osProfile"]["linuxConfiguration"].is_null();
    let attach_os = p["storageProfile"]["osDisk"]["createOption"] == json!("Attach");
    let os_type = was("/properties/storageProfile/osDisk/osType")
        .and_then(|v| v.as_str().map(String::from))
        .or_else(|| {
            p["storageProfile"]["osDisk"]["osType"]
                .as_str()
                .map(String::from)
        })
        .unwrap_or_else(|| if linux { "Linux" } else { "Windows" }.to_string());
    let os = &mut p["storageProfile"]["osDisk"];
    for key in [
        "name",
        "diskSizeGB",
        "managedDisk",
        "caching",
        "createOption",
    ] {
        if os[key].is_null() {
            if let Some(old) = was(&format!("/properties/storageProfile/osDisk/{key}")) {
                os[key] = old;
            }
        }
    }
    if os["name"].is_null() {
        os["name"] = match os["managedDisk"]["id"].as_str() {
            Some(i) if attach_os => json!(name_of(i)),
            _ => json!(format!("{name}_OsDisk_1_{}", host.ids.uuid().simple())),
        };
    }
    os["osType"] = json!(os_type);
    let disk_name = os["name"].as_str().unwrap_or_default().to_string();
    let disk_id = os["managedDisk"]["id"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| format!("{group}/providers/Microsoft.Compute/disks/{disk_name}"));
    os["managedDisk"]["id"] = json!(disk_id);
    let existing = disks::get(engine, sb, &disk_id);
    if os["diskSizeGB"].is_null() {
        os["diskSizeGB"] = existing
            .as_ref()
            .map(|d| d.body["properties"]["diskSizeGB"].clone())
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| json!(30));
    }
    let os_size = os["diskSizeGB"].as_u64().unwrap_or(30);
    let os_sku = os["managedDisk"]["storageAccountType"]
        .as_str()
        .unwrap_or("Standard_LRS")
        .to_string();
    if existing.is_none() {
        disks::create_for_vm(
            engine,
            sb,
            NewDisk {
                group: &group,
                name: &disk_name,
                vm: &vm_id,
                location: &location,
                sku: &os_sku,
                size: os_size,
                os: Some(&os_type),
                option: "FromImage",
                created: &created,
                unique: host.ids.uuid().to_string(),
                power,
            },
        )?;
    } else {
        disks::attach(engine, sb, &disk_id, &vm_id, power)?;
        grow(engine, sb, &disk_id, os_size)?;
    }

    if let Some(data) = p["storageProfile"]["dataDisks"].as_array_mut() {
        data.retain(|d| d["toBeDetached"] != json!(true));
        for d in data {
            let disk_id = match d["managedDisk"]["id"].as_str() {
                Some(i) => i.to_string(),
                None => {
                    let n = d["name"].as_str().map(String::from).unwrap_or_else(|| {
                        format!(
                            "{name}_disk{}_{}",
                            d["lun"].as_u64().unwrap_or_default() + 1,
                            host.ids.uuid().simple()
                        )
                    });
                    d["name"] = json!(n);
                    format!("{group}/providers/Microsoft.Compute/disks/{n}")
                }
            };
            d["managedDisk"]["id"] = json!(disk_id);
            if d["name"].is_null() {
                d["name"] = json!(name_of(&disk_id));
            }
            if d["caching"].is_null() {
                d["caching"] = json!("None");
            }
            match disks::get(engine, sb, &disk_id) {
                Some(rec) => {
                    disks::attach(engine, sb, &disk_id, &vm_id, power)?;
                    if let Some(size) = d["diskSizeGB"].as_u64() {
                        grow(engine, sb, &disk_id, size)?;
                    } else {
                        d["diskSizeGB"] = rec.body["properties"]["diskSizeGB"].clone();
                    }
                    if d["managedDisk"]["storageAccountType"].is_null() {
                        d["managedDisk"]["storageAccountType"] = rec.body["sku"]["name"].clone();
                    }
                }
                None => {
                    let sku = d["managedDisk"]["storageAccountType"]
                        .as_str()
                        .unwrap_or("Standard_LRS")
                        .to_string();
                    d["managedDisk"]["storageAccountType"] = json!(sku);
                    let size = d["diskSizeGB"].as_u64().unwrap_or(30);
                    d["diskSizeGB"] = json!(size);
                    disks::create_for_vm(
                        engine,
                        sb,
                        NewDisk {
                            group: &group,
                            name: name_of(&disk_id),
                            vm: &vm_id,
                            location: &location,
                            sku: &sku,
                            size,
                            os: None,
                            option: d["createOption"].as_str().unwrap_or("Empty"),
                            created: &created,
                            unique: host.ids.uuid().to_string(),
                            power,
                        },
                    )?;
                }
            }
        }
    } else {
        p["storageProfile"]["dataDisks"] = json!([]);
    }

    if let Some(old) = previous {
        let now: Vec<String> = held_disks(&body)
            .into_iter()
            .map(|(i, _)| i.to_ascii_lowercase())
            .collect();
        for (disk, _) in held_disks(old) {
            if !now.contains(&disk.to_ascii_lowercase()) {
                disks::release(engine, sb, &disk, false)?;
            }
        }
        let nics: Vec<String> = nic_ids(&body)
            .into_iter()
            .map(|(i, _)| i.to_ascii_lowercase())
            .collect();
        for (nic, _) in nic_ids(old) {
            if !nics.contains(&nic.to_ascii_lowercase()) {
                link_nic(engine, sb, &nic, None)?;
            }
        }
    }
    for (nic, _) in nic_ids(&body) {
        link_nic(engine, sb, &nic, Some(&vm_id))?;
    }
    Ok(Some(engine.replace(sb, rec, body)?.body))
}

/// A larger size asked for through the virtual machine grows its disk.
fn grow(engine: &CrudEngine, sb: &SandboxId, disk: &str, size: u64) -> Result<(), CloudError> {
    if let Some(rec) = disks::get(engine, sb, disk) {
        if rec.body["properties"]["diskSizeGB"]
            .as_u64()
            .is_some_and(|have| have < size)
        {
            let mut body = rec.body.clone();
            body["properties"]["diskSizeGB"] = json!(size);
            body["properties"]["diskSizeBytes"] = json!(size << 30);
            engine.replace(sb, rec, body)?;
        }
    }
    Ok(())
}

fn link_nic(
    engine: &CrudEngine,
    sb: &SandboxId,
    nic: &str,
    vm: Option<&str>,
) -> Result<(), CloudError> {
    if let Some(rec) = engine.get(sb, GENERIC_RESOURCE, &nic.to_ascii_lowercase()) {
        let mut body = rec.body.clone();
        match vm {
            Some(vm) => body["properties"]["virtualMachine"] = json!({"id": vm}),
            None => {
                if let Some(p) = body["properties"].as_object_mut() {
                    p.remove("virtualMachine");
                }
            }
        }
        engine.replace(sb, rec, body)?;
    }
    Ok(())
}

/// The public IP addresses of a deleted network interface can be used or deleted again.
fn free_public_ips(engine: &CrudEngine, sb: &SandboxId, nic: &Value) -> Result<(), CloudError> {
    for c in items(&nic["properties"]["ipConfigurations"]) {
        let ip = c["properties"]["publicIPAddress"]["id"].as_str();
        let key = ip.unwrap_or_default().to_ascii_lowercase();
        if let Some(rec) = engine.get(sb, GENERIC_RESOURCE, &key) {
            let mut body = rec.body.clone();
            if let Some(p) = body["properties"].as_object_mut() {
                p.remove("ipConfiguration");
            }
            engine.replace(sb, rec, body)?;
        }
    }
    Ok(())
}

/// Delete options decide what goes with a virtual machine; the rest is detached.
pub fn release(engine: &CrudEngine, sb: &SandboxId, vm: &Value) -> Result<(), CloudError> {
    for (disk, delete) in held_disks(vm) {
        disks::release(engine, sb, &disk, delete)?;
    }
    for (nic, delete) in nic_ids(vm) {
        if delete {
            let gone = engine.delete(sb, GENERIC_RESOURCE, &nic.to_ascii_lowercase());
            if let Some(gone) = gone {
                free_public_ips(engine, sb, &gone.body)?;
            }
        } else {
            link_nic(engine, sb, &nic, None)?;
        }
    }
    Ok(())
}

pub fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(o) => o.values().all(Value::is_null),
        _ => false,
    }
}
