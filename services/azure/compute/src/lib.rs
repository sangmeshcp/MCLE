#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::shaper::{arm_id, delete_descendants, seed_child};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const VM: &str = "virtual_machine";
const DISK: &str = "disk";
const POWER: &str = "power_state";

/// Generic ARM CRUD for virtual machines, extensions and managed disks. A virtual machine
/// gets its vmId and an OS disk resource, never returns its admin password, and has a
/// power state that the start/stop/deallocate actions change.
pub struct Compute {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Compute {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })
}

fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(o) => o.values().all(Value::is_null),
        _ => false,
    }
}

/// `/subscriptions/{s}/resourceGroups/{rg}` of an ARM id.
fn resource_group(id: &str) -> String {
    id.split('/').take(5).collect::<Vec<_>>().join("/")
}

fn instance_view(state: &str) -> Value {
    let display = match state {
        "deallocated" => "VM deallocated",
        "stopped" => "VM stopped",
        _ => "VM running",
    };
    json!({"statuses": [
        {"code": "ProvisioningState/succeeded", "level": "Info", "displayStatus": "Provisioning succeeded"},
        {"code": format!("PowerState/{state}"), "level": "Info", "displayStatus": display}
    ]})
}

impl Compute {
    fn power(
        &self,
        ctx: &RequestContext,
        vm: &str,
        set: Option<&str>,
    ) -> Result<String, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let key = vm.to_ascii_lowercase();
        if engine.get(sb, VM, &key).is_none() {
            return Err(CloudError::not_found(format!(
                "The Resource 'Microsoft.Compute/virtualMachines/{}' was not found.",
                vm.rsplit('/').next().unwrap_or_default()
            ))
            .with_code("ResourceNotFound"));
        }
        let id = format!("{key}/power");
        let current = engine.get(sb, POWER, &id);
        let state = current
            .as_ref()
            .and_then(|r| r.body["state"].as_str().map(String::from))
            .unwrap_or_else(|| "running".into());
        let Some(next) = set else { return Ok(state) };
        let body = json!({"state": next});
        match current {
            Some(rec) => {
                engine.replace(sb, rec, body)?;
            }
            None => {
                let t = CrudTarget {
                    id,
                    name: "power".into(),
                    parent: format!("{key}/"),
                };
                engine.create(sb, POWER, &t, body)?;
            }
        }
        Ok(next.to_string())
    }

    /// Fill in what Azure computes for a virtual machine, and create its OS disk.
    fn shape_vm(
        &self,
        ctx: &RequestContext,
        id: &str,
        previous: Option<&Value>,
    ) -> Result<Option<Value>, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let Some(rec) = engine.get(sb, VM, &id.to_ascii_lowercase()) else {
            return Ok(None);
        };
        let name = id.rsplit('/').next().unwrap_or_default().to_string();
        let mut body = rec.body.clone();
        let prev = |path: &[&str]| {
            let mut v = previous?;
            for k in path {
                v = v.get(*k)?;
            }
            v.as_str().map(String::from)
        };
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
        p["vmId"] = json!(prev(&["properties", "vmId"]).unwrap_or_else(|| self
            .host
            .ids
            .uuid()
            .to_string()));
        let created = rec
            .created
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();
        p["timeCreated"] = json!(created);
        let linux = !p["osProfile"]["linuxConfiguration"].is_null();
        let disk_name = prev(&["properties", "storageProfile", "osDisk", "name"])
            .or_else(|| {
                p["storageProfile"]["osDisk"]["name"]
                    .as_str()
                    .map(String::from)
            })
            .unwrap_or_else(|| format!("{name}_OsDisk_1_{}", self.host.ids.uuid().simple()));
        let disk_id = format!(
            "{}/providers/Microsoft.Compute/disks/{disk_name}",
            resource_group(id)
        );
        let os = &mut p["storageProfile"]["osDisk"];
        os["name"] = json!(disk_name);
        os["osType"] = json!(if linux { "Linux" } else { "Windows" });
        if os["diskSizeGB"].is_null() {
            os["diskSizeGB"] = json!(30);
        }
        os["managedDisk"]["id"] = json!(disk_id);
        let sku = os["managedDisk"]["storageAccountType"]
            .as_str()
            .unwrap_or("Standard_LRS")
            .to_string();
        let size = os["diskSizeGB"].clone();
        if engine
            .get(sb, DISK, &disk_id.to_ascii_lowercase())
            .is_none()
        {
            seed_child(
                engine,
                sb,
                DISK,
                &format!("{}/providers/Microsoft.Compute", resource_group(id)),
                &format!("disks/{disk_name}"),
                json!({"location": body["location"], "tags": {}, "managedBy": body["id"],
                    "sku": {"name": sku},
                    "properties": {"osType": if linux { "Linux" } else { "Windows" },
                        "diskSizeGB": size, "diskState": "Attached", "provisioningState": "Succeeded",
                        "creationData": {"createOption": "FromImage"}, "timeCreated": created}}),
            )?;
        }
        Ok(Some(engine.replace(sb, rec, body)?.body))
    }

    /// The OS disk outlives its virtual machine unless its delete option says otherwise.
    fn release_disk(&self, ctx: &RequestContext, vm: &Value) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let os = &vm["properties"]["storageProfile"]["osDisk"];
        let Some(disk_id) = os["managedDisk"]["id"].as_str() else {
            return Ok(());
        };
        let key = disk_id.to_ascii_lowercase();
        if os["deleteOption"] == json!("Delete") {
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
}

#[async_trait::async_trait]
impl ServiceFacade for Compute {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let id = arm_id(&input.path);
        let vm = id.rsplit_once('/').map(|(v, _)| v).unwrap_or_default();
        let action = match meta.name {
            "VirtualMachines_InstanceView" => None,
            "VirtualMachines_Start" | "VirtualMachines_Restart" => Some("running"),
            "VirtualMachines_PowerOff" => Some("stopped"),
            "VirtualMachines_Deallocate" => Some("deallocated"),
            _ => {
                return self.crud(ctx, meta, &id, input).await;
            }
        };
        let state = self.power(ctx, vm, action)?;
        Ok(match action {
            None => OpOutput::json(instance_view(&state)),
            Some(_) => OpOutput::empty(200),
        })
    }
}

impl Compute {
    async fn crud(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        id: &str,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("compute", meta.name))?;
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let previous = engine
            .get(sb, binding.resource, &id.to_ascii_lowercase())
            .map(|r| r.body);
        let mut out = self.generic.serve(ctx, meta, input).await?;
        match (binding.resource, binding.verb) {
            (VM, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(body) = self.shape_vm(ctx, id, previous.as_ref())? {
                    out.body = Body::Json(body);
                }
            }
            (VM, CrudVerb::Delete) => {
                if let Some(vm) = &previous {
                    self.release_disk(ctx, vm)?;
                }
                delete_descendants(engine, sb, id);
            }
            _ => {}
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(
            resource_group(
                "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Compute/virtualMachines/vm"
            ),
            "/subscriptions/s/resourceGroups/rg"
        );
        assert!(is_empty(&json!({})));
        assert!(is_empty(&json!({"ultraSSDEnabled": null})));
        assert!(!is_empty(&json!({"ultraSSDEnabled": false})));
    }
}
