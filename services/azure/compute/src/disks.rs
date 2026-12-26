//! Managed disk rules and the link between a disk and the virtual machine that holds it.

use mcle_cloud_azure::shaper::seed_child;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{CloudError, CrudRecord, SandboxId};
use serde_json::{json, Value};

pub const DISK: &str = "disk";
const FOUR_TIB_GB: u64 = 4096;

/// Power state of the virtual machine that holds a disk.
pub fn disk_state(power: &str) -> &'static str {
    if power == "deallocated" {
        "Reserved"
    } else {
        "Attached"
    }
}

pub fn get(engine: &CrudEngine, sb: &SandboxId, id: &str) -> Option<CrudRecord> {
    engine.get(sb, DISK, &id.to_ascii_lowercase())
}

pub fn owner(disk: &Value) -> Option<&str> {
    disk["managedBy"].as_str()
}

fn operation_not_allowed(msg: String) -> CloudError {
    CloudError::conflict(msg).with_code("OperationNotAllowed")
}

fn invalid_parameter(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("InvalidParameter")
}

pub fn invalid_reference(target: &str, referrer: &str) -> CloudError {
    CloudError::invalid(format!(
        "Resource {target} referenced by resource {referrer} was not found. Please make sure that \
         the referenced resource exists, and that both resources are in the same region."
    ))
    .with_code("InvalidResourceReference")
}

pub fn in_use(disk: &str, vm: &str) -> CloudError {
    operation_not_allowed(format!(
        "Disk {} is attached to VM {vm}.",
        disk.rsplit('/').next().unwrap_or(disk)
    ))
}

/// Check a disk create or update. `previous` is the stored disk, `next` the body as it will be,
/// `power` the power state of the virtual machine holding it.
pub fn validate(
    engine: &CrudEngine,
    sb: &SandboxId,
    id: &str,
    previous: Option<&Value>,
    next: &Value,
    power: Option<&str>,
) -> Result<(), CloudError> {
    let p = &next["properties"];
    let size = p["diskSizeGB"].as_u64();
    let sku = next["sku"]["name"].as_str();
    if let Some(sku) = sku {
        const SKUS: [&str; 7] = [
            "Standard_LRS",
            "Premium_LRS",
            "StandardSSD_LRS",
            "Premium_ZRS",
            "StandardSSD_ZRS",
            "UltraSSD_LRS",
            "PremiumV2_LRS",
        ];
        if !SKUS.iter().any(|s| s.eq_ignore_ascii_case(sku)) {
            return Err(invalid_parameter(format!(
                "The value '{sku}' of parameter 'sku.name' is not allowed."
            )));
        }
    }
    let ultra = sku.is_some_and(|s| s.starts_with("UltraSSD") || s.starts_with("PremiumV2"));
    let max = if ultra { 65536 } else { 32767 };
    if size.is_some_and(|s| s == 0 || s > max) {
        return Err(invalid_parameter(format!(
            "The disk size must be between 1 and {max} GB."
        )));
    }
    let Some(old) = previous else {
        let data = &p["creationData"];
        let option = data["createOption"].as_str().ok_or_else(|| {
            invalid_parameter("Required parameter 'creationData.createOption' is missing.")
        })?;
        match option {
            "Empty" if size.is_none() => {
                return Err(invalid_parameter(
                    "Required parameter 'diskSizeGB' is missing for an empty disk.",
                ))
            }
            "Copy" | "Restore" | "CopyStart" => {
                let source = data["sourceResourceId"].as_str().ok_or_else(|| {
                    invalid_parameter(
                        "Required parameter 'creationData.sourceResourceId' is missing.",
                    )
                })?;
                let key = source.to_ascii_lowercase();
                let found = get(engine, sb, source).map(|r| r.body).or_else(|| {
                    engine
                        .get(sb, mcle_cloud_azure::shaper::GENERIC_RESOURCE, &key)
                        .map(|r| r.body)
                });
                let found = found.ok_or_else(|| invalid_reference(source, id))?;
                if let (Some(want), Some(have)) = (size, found["properties"]["diskSizeGB"].as_u64())
                {
                    if want < have {
                        return Err(invalid_parameter(
                            "The disk size cannot be smaller than the source resource.",
                        ));
                    }
                }
            }
            "Empty"
            | "FromImage"
            | "Import"
            | "ImportSecure"
            | "Upload"
            | "UploadPreparedSecure"
            | "Attach" => {}
            other => {
                return Err(invalid_parameter(format!(
                    "The value '{other}' of parameter 'creationData.createOption' is not allowed."
                )))
            }
        }
        return Ok(());
    };
    let had = old["properties"]["diskSizeGB"].as_u64();
    let attached = owner(old);
    if let (Some(want), Some(have)) = (size, had) {
        if want < have {
            return Err(operation_not_allowed(format!(
                "Disk size can only be increased: it is {have} GB and {want} GB was requested."
            )));
        }
        let running = attached.is_some() && power != Some("deallocated");
        let os = !old["properties"]["osType"].is_null();
        if want > have && running && (os || (have <= FOUR_TIB_GB && want > FOUR_TIB_GB)) {
            return Err(operation_not_allowed(
                "Cannot resize this disk while it is attached to a running VM. Deallocate the VM \
                 and try again."
                    .into(),
            ));
        }
    }
    if let (Some(new), Some(old_sku)) = (sku, old["sku"]["name"].as_str()) {
        if !new.eq_ignore_ascii_case(old_sku) && attached.is_some() && power != Some("deallocated")
        {
            return Err(operation_not_allowed(
                "Changing the disk SKU requires the VM to be deallocated.".into(),
            ));
        }
    }
    let old_option = &old["properties"]["creationData"]["createOption"];
    let new_option = &p["creationData"]["createOption"];
    if !new_option.is_null() && !old_option.is_null() && new_option != old_option {
        return Err(CloudError::conflict(
            "Changing property 'creationData.createOption' is not allowed.",
        )
        .with_code("PropertyChangeNotAllowed"));
    }
    Ok(())
}

/// Fields Azure computes for a disk, kept across updates.
pub fn settle(
    engine: &CrudEngine,
    sb: &SandboxId,
    id: &str,
    previous: Option<&Value>,
    uuid: impl FnOnce() -> String,
) -> Result<Option<Value>, CloudError> {
    let Some(rec) = get(engine, sb, id) else {
        return Ok(None);
    };
    let mut body = rec.body.clone();
    let created = rec
        .created
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    let prior = |k: &str| previous.map(|b| b["properties"][k].clone());
    let managed_by = previous.and_then(|b| b.get("managedBy")).cloned();
    if let Some(o) = body.as_object_mut() {
        match managed_by {
            Some(m) => o.insert("managedBy".into(), m),
            None => o.remove("managedBy"),
        };
    }
    let p = &mut body["properties"];
    for k in [
        "creationData",
        "diskSizeGB",
        "osType",
        "diskState",
        "uniqueId",
    ] {
        if let Some(v) = prior(k).filter(|v| !v.is_null()) {
            if k == "diskState" || p[k].is_null() || k == "uniqueId" {
                p[k] = v;
            }
        }
    }
    if p["uniqueId"].is_null() {
        p["uniqueId"] = json!(uuid());
    }
    if let Some(gb) = p["diskSizeGB"].as_u64() {
        p["diskSizeBytes"] = json!(gb << 30);
    }
    p["timeCreated"] = json!(created);
    Ok(Some(engine.replace(sb, rec, body)?.body))
}

/// Point a disk at the virtual machine that now holds it.
pub fn attach(
    engine: &CrudEngine,
    sb: &SandboxId,
    disk: &str,
    vm: &str,
    power: &str,
) -> Result<(), CloudError> {
    if let Some(rec) = get(engine, sb, disk) {
        let mut body = rec.body.clone();
        body["managedBy"] = json!(vm);
        body["properties"]["diskState"] = json!(disk_state(power));
        engine.replace(sb, rec, body)?;
    }
    Ok(())
}

/// Detach a disk, or delete it when its delete option says so.
pub fn release(
    engine: &CrudEngine,
    sb: &SandboxId,
    disk: &str,
    delete: bool,
) -> Result<(), CloudError> {
    let key = disk.to_ascii_lowercase();
    if delete {
        engine.delete(sb, DISK, &key);
    } else if let Some(rec) = engine.get(sb, DISK, &key) {
        let mut body = rec.body.clone();
        if let Some(o) = body.as_object_mut() {
            o.remove("managedBy");
        }
        body["properties"]["diskState"] = json!("Unattached");
        engine.replace(sb, rec, body)?;
    }
    Ok(())
}

pub struct NewDisk<'a> {
    pub group: &'a str,
    pub name: &'a str,
    pub vm: &'a str,
    pub location: &'a Value,
    pub sku: &'a str,
    pub size: u64,
    pub os: Option<&'a str>,
    pub option: &'a str,
    pub created: &'a str,
    pub unique: String,
    pub power: &'a str,
}

/// Create the managed disk a virtual machine asks for.
pub fn create_for_vm(
    engine: &CrudEngine,
    sb: &SandboxId,
    d: NewDisk<'_>,
) -> Result<(), CloudError> {
    let mut properties = json!({"diskSizeGB": d.size, "diskSizeBytes": d.size << 30,
        "diskState": disk_state(d.power), "provisioningState": "Succeeded", "uniqueId": d.unique,
        "creationData": {"createOption": d.option}, "timeCreated": d.created,
        "encryption": {"type": "EncryptionAtRestWithPlatformKey"},
        "networkAccessPolicy": "AllowAll", "publicNetworkAccess": "Enabled"});
    if let Some(os) = d.os {
        properties["osType"] = json!(os);
    }
    seed_child(
        engine,
        sb,
        DISK,
        &format!("{}/providers/Microsoft.Compute", d.group),
        &format!("disks/{}", d.name),
        json!({"location": d.location, "tags": {}, "managedBy": d.vm,
            "sku": {"name": d.sku}, "properties": properties}),
    )
}
