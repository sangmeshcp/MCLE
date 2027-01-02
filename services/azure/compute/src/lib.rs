#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod disks;
mod sizes;
mod vm;
mod vmss;

use disks::DISK;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants, descendants, merge};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CloudId, CrudVerb, Host, LroBehavior, OpId, OpInput, OpMeta,
    OpOutput, RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use vm::{invalid_parameter, name_of, VM};

const POWER: &str = "power_state";
const EXTENSION: &str = "extension";

/// Virtual machines, extensions and managed disks. No machine is started: the power state,
/// the disk attachments and the references to other resources are what behaves.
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

fn vm_not_found(vm: &str) -> CloudError {
    CloudError::not_found(format!(
        "The Resource 'Microsoft.Compute/virtualMachines/{}' was not found.",
        name_of(vm)
    ))
    .with_code("ResourceNotFound")
}

fn status(code: &str, display: &str) -> Value {
    json!({"code": code, "level": "Info", "displayStatus": display})
}

impl Compute {
    /// The power state of a virtual machine; a new one runs.
    fn power(&self, ctx: &RequestContext, vm: &str) -> String {
        let id = format!("{}/power", vm.to_ascii_lowercase());
        self.generic
            .engine()
            .get(&ctx.sandbox, POWER, &id)
            .and_then(|r| r.body["state"].as_str().map(String::from))
            .unwrap_or_else(|| "running".into())
    }

    /// Record a new power state and move the machine's disks to the matching state.
    fn set_power(&self, ctx: &RequestContext, vm: &Value, state: &str) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let id = vm["id"].as_str().unwrap_or_default();
        let key = id.to_ascii_lowercase();
        let record = format!("{key}/power");
        let body = json!({"state": state});
        match engine.get(sb, POWER, &record) {
            Some(rec) => {
                engine.replace(sb, rec, body)?;
            }
            None => {
                let t = CrudTarget {
                    id: record,
                    name: "power".into(),
                    parent: format!("{key}/"),
                };
                engine.create(sb, POWER, &t, body)?;
            }
        }
        for (disk, _) in vm::held_disks(vm) {
            disks::attach(engine, sb, &disk, id, state)?;
        }
        Ok(())
    }

    fn instance_view(&self, ctx: &RequestContext, vm: &Value) -> Value {
        let id = vm["id"].as_str().unwrap_or_default();
        let state = self.power(ctx, id);
        let display = match state.as_str() {
            "deallocated" => "VM deallocated",
            "stopped" => "VM stopped",
            _ => "VM running",
        };
        let ready = || status("ProvisioningState/succeeded", "Provisioning succeeded");
        let disks: Vec<Value> = vm::held_disks(vm)
            .iter()
            .map(|(d, _)| json!({"name": name_of(d), "statuses": [ready()]}))
            .collect();
        let extensions: Vec<Value> = descendants(self.generic.engine(), &ctx.sandbox, id)
            .into_iter()
            .filter(|r| r.resource_type == EXTENSION)
            .map(|r| {
                json!({"name": r.name, "type": format!("{}.{}",
                        r.body["properties"]["publisher"].as_str().unwrap_or_default(),
                        r.body["properties"]["type"].as_str().unwrap_or_default()),
                    "typeHandlerVersion": r.body["properties"]["typeHandlerVersion"],
                    "statuses": [ready()]})
            })
            .collect();
        let mut view = json!({"statuses": [ready(), status(&format!("PowerState/{state}"), display)],
            "disks": disks, "extensions": extensions});
        if let Some(n) = vm["properties"]["osProfile"]["computerName"].as_str() {
            view["computerName"] = json!(n);
        }
        view
    }

    fn stored_vm(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.generic
            .engine()
            .get(&ctx.sandbox, VM, &id.to_ascii_lowercase())
            .map(|r| r.body)
            .ok_or_else(|| vm_not_found(id))
    }

    fn accepted(&self, ctx: &RequestContext, resource: &str) -> OpOutput {
        if self.host.lro.delay_ms() == 0 {
            return OpOutput::empty(200);
        }
        let op = self.host.lro.start(
            &ctx.sandbox,
            CloudId::AZURE,
            LroBehavior::Action,
            Some(resource.to_ascii_lowercase()),
            Value::Null,
        );
        let mut out = OpOutput::empty(202);
        out.headers
            .extend(mcle_cloud_azure::lro_headers(&op, &ctx.public_base_url));
        out
    }

    fn action(
        &self,
        ctx: &RequestContext,
        op: &str,
        vm: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let body = self.stored_vm(ctx, vm)?;
        let now = self.power(ctx, vm);
        let next = match op {
            "VirtualMachines_Start" | "VirtualMachines_Restart" | "VirtualMachines_Redeploy" => {
                "running"
            }
            // Powering off a deallocated machine leaves it deallocated.
            "VirtualMachines_PowerOff" if now == "deallocated" => "deallocated",
            "VirtualMachines_PowerOff" => "stopped",
            "VirtualMachines_Deallocate" => {
                let hibernate = input
                    .query("hibernate")
                    .is_some_and(|v| v.eq_ignore_ascii_case("true"));
                let enabled = body["properties"]["additionalCapabilities"]["hibernationEnabled"]
                    == json!(true);
                if hibernate && !enabled {
                    return Err(CloudError::conflict(
                        "The VM does not support hibernation. Enable it with \
                         additionalCapabilities.hibernationEnabled.",
                    )
                    .with_code("OperationNotAllowed"));
                }
                "deallocated"
            }
            _ => now.as_str(),
        };
        self.set_power(ctx, &body, next)?;
        Ok(self.accepted(ctx, vm))
    }

    fn sizes(&self, ctx: &RequestContext, vm: &str) -> Result<OpOutput, CloudError> {
        self.stored_vm(ctx, vm)?;
        let value: Vec<Value> = sizes::SIZES
            .iter()
            .map(|(name, cores, memory, disks)| {
                json!({"name": name, "numberOfCores": cores, "memoryInMB": memory,
                    "maxDataDiskCount": disks, "osDiskSizeInMB": 1047552,
                    "resourceDiskSizeInMB": memory * 2})
            })
            .collect();
        Ok(OpOutput::json(json!({"value": value})))
    }

    fn by_location(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let sub = input
            .param("subscriptionId")
            .ok_or_else(|| CloudError::invalid("missing subscription"))?;
        let location = input.param("location").unwrap_or_default().to_string();
        let prefix = format!("/subscriptions/{sub}/").to_ascii_lowercase();
        let value: Vec<Value> = self
            .generic
            .engine()
            .list(&ctx.sandbox, VM, &prefix)
            .into_iter()
            .filter(|r| {
                r.body["location"]
                    .as_str()
                    .is_some_and(|l| l.eq_ignore_ascii_case(&location))
            })
            .map(|r| r.body)
            .collect();
        Ok(OpOutput::json(json!({"value": value})))
    }

    /// `attachDetachDataDisks`: change the data disks without rewriting the machine.
    fn attach_detach(
        &self,
        ctx: &RequestContext,
        vm: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let previous = self.stored_vm(ctx, vm)?;
        let mut next = previous.clone();
        let mut data: Vec<Value> = vm::data_disks(&previous).into_iter().cloned().collect();
        let id_of = |d: &Value| {
            d["managedDisk"]["id"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase()
        };
        for d in input.body["dataDisksToDetach"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let disk = d["diskId"]
                .as_str()
                .ok_or_else(|| invalid_parameter("Required parameter 'diskId' is missing."))?;
            let before = data.len();
            data.retain(|x| id_of(x) != disk.to_ascii_lowercase());
            if data.len() == before {
                return Err(invalid_parameter(format!(
                    "Disk {disk} is not attached to this virtual machine."
                )));
            }
        }
        for d in input.body["dataDisksToAttach"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let disk = d["diskId"]
                .as_str()
                .ok_or_else(|| invalid_parameter("Required parameter 'diskId' is missing."))?;
            if data.iter().any(|x| id_of(x) == disk.to_ascii_lowercase()) {
                continue;
            }
            let lun = d["lun"].as_u64().unwrap_or_else(|| {
                (0..)
                    .find(|l| data.iter().all(|x| x["lun"] != json!(l)))
                    .unwrap_or_default()
            });
            let mut item = json!({"lun": lun, "createOption": "Attach",
                "managedDisk": {"id": disk}, "name": name_of(disk)});
            for k in ["caching", "deleteOption", "writeAcceleratorEnabled"] {
                if !d[k].is_null() {
                    item[k] = d[k].clone();
                }
            }
            data.push(item);
        }
        next["properties"]["storageProfile"]["dataDisks"] = Value::Array(data);
        let power = self.power(ctx, vm);
        let id = previous["id"].as_str().unwrap_or(vm).to_string();
        vm::validate(engine, sb, &id, Some(&previous), &next, &power)?;
        let rec = engine
            .get(sb, VM, &vm.to_ascii_lowercase())
            .ok_or_else(|| vm_not_found(vm))?;
        engine.replace(sb, rec, next)?;
        let body = vm::shape(&self.host, engine, sb, &id, Some(&previous), &power)?
            .ok_or_else(|| vm_not_found(vm))?;
        Ok(OpOutput::json(body["properties"]["storageProfile"].clone()))
    }

    fn crud(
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
        let writes = matches!(binding.verb, CrudVerb::Upsert | CrudVerb::Update)
            && (binding.verb == CrudVerb::Upsert || previous.is_some());
        let mut next = input.body.clone();
        if input.method.eq_ignore_ascii_case("PATCH") {
            if let Some(old) = &previous {
                next = old.clone();
                merge(&mut next, &input.body);
            }
        } else if let Some(old) = &previous {
            if next["location"].is_null() {
                next["location"] = old["location"].clone();
            }
        }
        let parent = id.rsplit_once('/').map(|(p, _)| p).unwrap_or_default();
        match binding.resource {
            VM if writes => {
                let power = self.power(ctx, id);
                vm::validate(engine, sb, id, previous.as_ref(), &next, &power)?;
            }
            DISK if writes => {
                let power = previous
                    .as_ref()
                    .and_then(disks::owner)
                    .map(|vm| self.power(ctx, vm));
                disks::validate(engine, sb, id, previous.as_ref(), &next, power.as_deref())?;
            }
            DISK if binding.verb == CrudVerb::Delete => {
                if let Some(vm) = previous.as_ref().and_then(disks::owner) {
                    return Err(disks::in_use(id, vm));
                }
            }
            EXTENSION if binding.verb != CrudVerb::Read && binding.verb != CrudVerb::List => {
                // `<vm>/extensions/<name>`
                let owner = parent.rsplit_once('/').map(|(v, _)| v).unwrap_or_default();
                self.stored_vm(ctx, owner).map_err(|e| {
                    CloudError::not_found(e.message).with_code("ParentResourceNotFound")
                })?;
                if self.power(ctx, owner) != "running" {
                    return Err(CloudError::conflict(
                        "Cannot modify extensions in the VM when the VM is not running.",
                    )
                    .with_code("OperationNotAllowed"));
                }
            }
            _ => {}
        }
        let view = input
            .query("$expand")
            .is_some_and(|v| v.eq_ignore_ascii_case("instanceView"));
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match (binding.resource, binding.verb) {
            (VM, CrudVerb::Upsert | CrudVerb::Update) => {
                let power = self.power(ctx, id);
                if let Some(body) =
                    vm::shape(&self.host, engine, sb, id, previous.as_ref(), &power)?
                {
                    out.body = Body::Json(body);
                }
            }
            (DISK, CrudVerb::Upsert | CrudVerb::Update) => {
                let ids = self.host.ids.clone();
                if let Some(body) =
                    disks::settle(engine, sb, id, previous.as_ref(), || ids.uuid().to_string())?
                {
                    out.body = Body::Json(body);
                }
            }
            (VM, CrudVerb::Read) if view => {
                if let Some(vm) = &previous {
                    let mut body = vm.clone();
                    body["properties"]["instanceView"] = self.instance_view(ctx, vm);
                    out.body = Body::Json(body);
                }
            }
            (VM, CrudVerb::Delete) => {
                if let Some(vm) = &previous {
                    vm::release(engine, sb, vm)?;
                }
                delete_descendants(engine, sb, id);
            }
            _ => {}
        }
        Ok(out)
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let id = arm_id(&input.path);
        let parent = id.rsplit_once('/').map(|(v, _)| v).unwrap_or_default();
        if meta.name.starts_with("VirtualMachineScaleSet") {
            return self.scale_sets(ctx, meta, input);
        }
        match meta.name {
            "VirtualMachines_InstanceView" => {
                let body = self.stored_vm(ctx, parent)?;
                Ok(OpOutput::json(self.instance_view(ctx, &body)))
            }
            "VirtualMachines_Start"
            | "VirtualMachines_Restart"
            | "VirtualMachines_PowerOff"
            | "VirtualMachines_Deallocate"
            | "VirtualMachines_Reapply"
            | "VirtualMachines_Redeploy" => self.action(ctx, meta.name, parent, &input),
            "VirtualMachines_ListAvailableSizes" => self.sizes(ctx, parent),
            "VirtualMachines_ListByLocation" => self.by_location(ctx, &input),
            "VirtualMachines_AttachDetachDataDisks" => self.attach_detach(ctx, parent, &input),
            _ => self.crud(ctx, meta, &id, input),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(
            vm::resource_group(
                "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Compute/virtualMachines/vm"
            ),
            "/subscriptions/s/resourceGroups/rg"
        );
        assert!(vm::is_empty(&json!({})));
        assert!(vm::is_empty(&json!({"ultraSSDEnabled": null})));
        assert!(!vm::is_empty(&json!({"ultraSSDEnabled": false})));
    }
}
