//! Virtual machine scale sets (Uniform orchestration): the model, the instances made from it,
//! scaling, instance power states and instance views. No machine is started.

use crate::sizes::SIZES;
use crate::vm::{invalid_parameter, is_empty, name_of};
use crate::{status, Compute};
use mcle_cloud_azure::shaper::{arm_id, delete_descendants, merge, GENERIC_RESOURCE};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{Body, CloudError, CrudRecord, CrudVerb, OpInput, OpMeta, OpOutput, RequestContext};
use serde_json::{json, Value};

const SET: &str = "scale_set";
const INSTANCE: &str = "scale_set_vm";
const COUNTER: &str = "scale_set_counter";
const MAX_CAPACITY: u64 = 1000;

fn set_not_found(id: &str) -> CloudError {
    CloudError::not_found(format!(
        "The Resource 'Microsoft.Compute/virtualMachineScaleSets/{}' was not found.",
        name_of(id)
    ))
    .with_code("ResourceNotFound")
}

fn instance_not_found(id: &str) -> CloudError {
    CloudError::not_found(format!(
        "The entity was not found: instance '{}'.",
        name_of(id)
    ))
    .with_code("NotFound")
}

/// Whether `subnet_id` names a subnet stored alone or inline on its network.
fn subnet_exists(compute: &Compute, ctx: &RequestContext, subnet_id: &str) -> bool {
    let engine = compute.generic.engine();
    let key = subnet_id.to_ascii_lowercase();
    if engine.get(&ctx.sandbox, GENERIC_RESOURCE, &key).is_some() {
        return true;
    }
    let Some((network, name)) = key.rsplit_once("/subnets/") else {
        return false;
    };
    engine
        .get(&ctx.sandbox, GENERIC_RESOURCE, network)
        .is_some_and(|n| {
            n.body["properties"]["subnets"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|s| {
                    s["name"]
                        .as_str()
                        .is_some_and(|x| x.eq_ignore_ascii_case(name))
                })
        })
}

fn validate(
    compute: &Compute,
    ctx: &RequestContext,
    previous: Option<&Value>,
    next: &Value,
) -> Result<(), CloudError> {
    if next["location"].as_str().is_none_or(str::is_empty) {
        return Err(invalid_parameter("The 'location' property is required."));
    }
    if let Some(old) = previous {
        let flat = |v: &Value| {
            v["location"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .replace(' ', "")
        };
        if flat(old) != flat(next) {
            return Err(
                CloudError::conflict("Changing property 'location' is not allowed.")
                    .with_code("PropertyChangeNotAllowed"),
            );
        }
    }
    let sku = &next["sku"];
    let capacity = match &sku["capacity"] {
        Value::Null => 0,
        v => v
            .as_u64()
            .filter(|c| *c <= MAX_CAPACITY)
            .ok_or_else(|| invalid_parameter("'sku.capacity' must be from 0 to 1000."))?,
    };
    let p = &next["properties"];
    let profile = &p["virtualMachineProfile"];
    if p["orchestrationMode"]
        .as_str()
        .is_some_and(|m| m.eq_ignore_ascii_case("Flexible"))
    {
        if capacity > 0 || !profile.is_null() {
            return Err(invalid_parameter(
                "MCLE supports Flexible scale sets only without a virtual machine profile or capacity.",
            ));
        }
        return Ok(());
    }
    if let Some(mode) = p["upgradePolicy"]["mode"].as_str() {
        if !["Automatic", "Manual", "Rolling"]
            .iter()
            .any(|m| m.eq_ignore_ascii_case(mode))
        {
            return Err(invalid_parameter("'upgradePolicy.mode' is not valid."));
        }
    }
    if profile.is_null() {
        return if capacity == 0 {
            Ok(())
        } else {
            Err(invalid_parameter(
                "Required parameter 'virtualMachineProfile' is missing.",
            ))
        };
    }
    let size = sku["name"]
        .as_str()
        .ok_or_else(|| invalid_parameter("Required parameter 'sku.name' is missing."))?;
    if !(size.starts_with("Standard_") || size.starts_with("Basic_")) {
        return Err(invalid_parameter(format!(
            "The value {size} provided for the VM size is not valid."
        )));
    }
    if profile["osProfile"]["adminUsername"].as_str().is_none()
        && profile["storageProfile"]["imageReference"]["id"].is_null()
    {
        return Err(invalid_parameter(
            "Required parameter 'osProfile.adminUsername' is missing.",
        ));
    }
    if profile["storageProfile"]["osDisk"].is_null() {
        return Err(invalid_parameter(
            "Required parameter 'storageProfile.osDisk' is missing.",
        ));
    }
    let interfaces = profile["networkProfile"]["networkInterfaceConfigurations"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            invalid_parameter("Required parameter 'networkInterfaceConfigurations' is missing.")
        })?;
    for nic in interfaces {
        let configs = nic["properties"]["ipConfigurations"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                invalid_parameter("Required parameter 'ipConfigurations' is missing.")
            })?;
        for c in configs {
            let subnet = c["properties"]["subnet"]["id"].as_str().ok_or_else(|| {
                invalid_parameter("Required parameter 'ipConfigurations.subnet.id' is missing.")
            })?;
            if !subnet_exists(compute, ctx, subnet) {
                return Err(
                    CloudError::invalid(format!("The resource '{subnet}' was not found."))
                        .with_code("InvalidResourceReference"),
                );
            }
        }
    }
    Ok(())
}

/// Secrets are accepted and never returned.
fn scrub(profile: &mut Value) {
    if let Some(os) = profile["osProfile"].as_object_mut() {
        os.remove("adminPassword");
        os.remove("customData");
    }
    for e in profile["extensionProfile"]["extensions"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        if let Some(p) = e["properties"].as_object_mut() {
            p.remove("protectedSettings");
        }
    }
}

fn is_automatic(set: &Value) -> bool {
    set["properties"]["upgradePolicy"]["mode"]
        .as_str()
        .is_some_and(|m| m.eq_ignore_ascii_case("Automatic"))
}

/// The suffix Azure gives instance computer names: the instance id in base 36, six digits.
fn suffix(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = [b'0'; 6];
    for slot in out.iter_mut().rev() {
        *slot = DIGITS[(n % 36) as usize];
        n /= 36;
    }
    String::from_utf8_lossy(&out).to_uppercase()
}

/// An instance's members that follow the set's model.
fn apply_model(set: &Value, instance: &mut Value) {
    let profile = &set["properties"]["virtualMachineProfile"];
    let n: u64 = instance["instanceId"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or_default();
    instance["sku"] = json!({"name": set["sku"]["name"], "tier": set["sku"]["tier"]});
    let p = &mut instance["properties"];
    p["hardwareProfile"] = json!({"vmSize": set["sku"]["name"]});
    let prefix = profile["osProfile"]["computerNamePrefix"]
        .as_str()
        .unwrap_or_else(|| set["name"].as_str().unwrap_or_default());
    let mut os = profile["osProfile"].clone();
    if let Some(o) = os.as_object_mut() {
        o.remove("computerNamePrefix");
        o.insert(
            "computerName".into(),
            json!(format!("{prefix}{}", suffix(n))),
        );
        p["osProfile"] = os;
    }
    for key in ["storageProfile", "licenseType"] {
        if !profile[key].is_null() {
            p[key] = profile[key].clone();
        }
    }
    p["latestModelApplied"] = json!(true);
}

impl Compute {
    fn set(&self, ctx: &RequestContext, id: &str) -> Result<CrudRecord, CloudError> {
        self.generic
            .engine()
            .get(&ctx.sandbox, SET, &id.to_ascii_lowercase())
            .ok_or_else(|| set_not_found(id))
    }

    /// The instances of a set, by instance id.
    fn instances(&self, ctx: &RequestContext, set: &str) -> Vec<CrudRecord> {
        let mut out = self.generic.engine().list(
            &ctx.sandbox,
            INSTANCE,
            &format!("{}/", set.to_ascii_lowercase()),
        );
        out.sort_by_key(|r| r.name.parse::<u64>().unwrap_or_default());
        out
    }

    fn save(&self, ctx: &RequestContext, rec: CrudRecord, body: Value) -> Result<(), CloudError> {
        self.generic
            .engine()
            .replace(&ctx.sandbox, rec, body)
            .map(drop)
    }

    fn add_instance(
        &self,
        ctx: &RequestContext,
        set: &CrudRecord,
        now: &str,
    ) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let counter = format!("{}/counter", set.id);
        let parent = format!("{}/", set.id);
        let previous = engine.get(sb, COUNTER, &counter);
        let n = previous
            .as_ref()
            .and_then(|r| r.body["next"].as_u64())
            .unwrap_or(0);
        let next = json!({"next": n + 1});
        match previous {
            Some(rec) => self.save(ctx, rec, next)?,
            None => {
                engine.create(
                    sb,
                    COUNTER,
                    &CrudTarget {
                        id: counter,
                        name: "counter".into(),
                        parent: parent.clone(),
                    },
                    next,
                )?;
            }
        }
        let body = &set.body;
        let display = body["id"].as_str().unwrap_or(&set.id);
        let name = body["name"].as_str().unwrap_or(&set.name);
        let zones = body["zones"].as_array().filter(|z| !z.is_empty());
        let mut instance = json!({
            "id": format!("{display}/virtualMachines/{n}"),
            "name": format!("{name}_{n}"),
            "type": "Microsoft.Compute/virtualMachineScaleSets/virtualMachines",
            "location": body["location"],
            "tags": body["tags"],
            "instanceId": n.to_string(),
            "properties": {"vmId": self.host.ids.uuid().to_string(),
                "provisioningState": "Succeeded", "timeCreated": now},
        });
        if let Some(zones) = zones {
            instance["zones"] = json!([zones[(n as usize) % zones.len()]]);
        }
        apply_model(body, &mut instance);
        instance["_power"] = json!("running");
        engine.create(
            sb,
            INSTANCE,
            &CrudTarget {
                id: format!("{}/virtualmachines/{n}", set.id),
                name: n.to_string(),
                parent,
            },
            instance,
        )?;
        Ok(())
    }

    /// Makes as many instances as the capacity asks for. Scaling in removes the highest ids.
    fn scale(&self, ctx: &RequestContext, set: &CrudRecord) -> Result<(), CloudError> {
        let want = set.body["sku"]["capacity"].as_u64().unwrap_or(0) as usize;
        let have = self.instances(ctx, &set.id);
        let now = self
            .host
            .clock
            .now()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();
        for _ in have.len()..want {
            self.add_instance(ctx, set, &now)?;
        }
        for extra in have.iter().skip(want) {
            self.generic
                .engine()
                .delete(&ctx.sandbox, INSTANCE, &extra.id);
        }
        Ok(())
    }

    /// Fill in what Azure computes after a write, then bring the instances in line.
    fn settle_set(
        &self,
        ctx: &RequestContext,
        id: &str,
        previous: Option<&Value>,
    ) -> Result<Value, CloudError> {
        let rec = self.set(ctx, id)?;
        let mut body = rec.body.clone();
        let created = rec
            .created
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();
        let was = |path: &str| previous.and_then(|p| p.pointer(path)).cloned();
        if !body["sku"].is_null() {
            if body["sku"]["capacity"].is_null() {
                body["sku"]["capacity"] = was("/sku/capacity").unwrap_or_else(|| json!(0));
            }
            if body["sku"]["tier"].is_null() {
                body["sku"]["tier"] = json!("Standard");
            }
        }
        let p = &mut body["properties"];
        if let Some(o) = p.as_object_mut() {
            if o.get("additionalCapabilities").is_some_and(is_empty) {
                o.remove("additionalCapabilities");
            }
        }
        p["uniqueId"] =
            was("/properties/uniqueId").unwrap_or_else(|| json!(self.host.ids.uuid().to_string()));
        p["timeCreated"] = json!(created);
        if p["orchestrationMode"].is_null() {
            p["orchestrationMode"] = json!("Uniform");
        }
        if !p["virtualMachineProfile"].is_null() {
            scrub(&mut p["virtualMachineProfile"]);
        }
        let changed = previous.is_some_and(|old| {
            old["sku"]["name"] != body["sku"]["name"]
                || old["properties"]["virtualMachineProfile"]
                    != body["properties"]["virtualMachineProfile"]
        });
        self.save(ctx, rec, body.clone())?;
        if changed {
            let automatic = is_automatic(&body);
            for instance in self.instances(ctx, id) {
                let mut next = instance.body.clone();
                if automatic {
                    apply_model(&body, &mut next);
                } else {
                    next["properties"]["latestModelApplied"] = json!(false);
                }
                self.save(ctx, instance, next)?;
            }
        }
        let rec = self.set(ctx, id)?;
        self.scale(ctx, &rec)?;
        Ok(body)
    }

    fn set_crud(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        verb: CrudVerb,
        id: &str,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let previous = engine
            .get(sb, SET, &id.to_ascii_lowercase())
            .map(|r| r.body);
        if matches!(verb, CrudVerb::Upsert | CrudVerb::Update) {
            let next = match (&previous, input.method.eq_ignore_ascii_case("PATCH")) {
                (Some(old), true) => {
                    let mut next = old.clone();
                    merge(&mut next, &input.body);
                    Some(next)
                }
                (None, true) => None,
                (old, false) => {
                    if let Some(old) = old {
                        if input.body["location"].is_null() {
                            input.body["location"] = old["location"].clone();
                        }
                    }
                    Some(input.body.clone())
                }
            };
            if let Some(next) = next {
                validate(self, ctx, previous.as_ref(), &next)?;
            }
        }
        // ARM answers 204 to a delete of what is not there.
        if matches!(verb, CrudVerb::Delete) && previous.is_none() {
            return Ok(OpOutput::empty(204));
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                out.body = Body::Json(self.settle_set(ctx, id, previous.as_ref())?);
            }
            CrudVerb::Delete => delete_descendants(engine, sb, id),
            _ => {}
        }
        Ok(out)
    }

    /// The instances a request body names; all of them when it names none or `*`.
    fn chosen(
        &self,
        ctx: &RequestContext,
        set: &str,
        input: &OpInput,
        required: bool,
    ) -> Result<Vec<CrudRecord>, CloudError> {
        let all = self.instances(ctx, set);
        let ids = match &input.body["instanceIds"] {
            Value::Null if !required => return Ok(all),
            v => v
                .as_array()
                .filter(|a| !a.is_empty())
                .ok_or_else(|| invalid_parameter("Required parameter 'instanceIds' is missing."))?,
        };
        if ids.iter().any(|i| i == "*") {
            return Ok(all);
        }
        ids.iter()
            .map(|i| {
                all.iter()
                    .find(|r| i.as_str() == Some(r.name.as_str()))
                    .cloned()
                    .ok_or_else(|| {
                        invalid_parameter(format!(
                            "The provided instanceId {i} is not an active Virtual Machine Scale Set VM instanceId."
                        ))
                    })
            })
            .collect()
    }

    fn power_instances(
        &self,
        ctx: &RequestContext,
        action: &str,
        instances: Vec<CrudRecord>,
    ) -> Result<(), CloudError> {
        for rec in instances {
            let mut body = rec.body.clone();
            let now = body["_power"].as_str().unwrap_or("running").to_string();
            let next = match action {
                "Start" | "Restart" | "Redeploy" => "running",
                // Powering off a deallocated machine leaves it deallocated.
                "PowerOff" if now == "deallocated" => "deallocated",
                "PowerOff" => "stopped",
                "Deallocate" => "deallocated",
                _ => continue,
            };
            body["_power"] = json!(next);
            self.save(ctx, rec, body)?;
        }
        Ok(())
    }

    fn instance_statuses(instance: &Value) -> Value {
        let state = instance["_power"].as_str().unwrap_or("running");
        let display = match state {
            "deallocated" => "VM deallocated",
            "stopped" => "VM stopped",
            _ => "VM running",
        };
        let mut view = json!({"statuses": [
            status("ProvisioningState/succeeded", "Provisioning succeeded"),
            status(&format!("PowerState/{state}"), display)]});
        if let Some(n) = instance["properties"]["osProfile"]["computerName"].as_str() {
            view["computerName"] = json!(n);
        }
        view
    }

    fn instance_body(rec: &CrudRecord, view: bool) -> Value {
        let mut body = rec.body.clone();
        if view {
            body["properties"]["instanceView"] = Self::instance_statuses(&rec.body);
        }
        if let Some(o) = body.as_object_mut() {
            o.remove("_power");
        }
        body
    }

    fn set_view(&self, ctx: &RequestContext, set: &str) -> Value {
        let n = self.instances(ctx, set).len();
        let statuses = if n == 0 {
            json!([])
        } else {
            json!([{"code": "ProvisioningState/succeeded", "count": n}])
        };
        json!({"virtualMachine": {"statusesSummary": statuses}, "extensions": [],
            "statuses": [status("ProvisioningState/succeeded", "Provisioning succeeded")]})
    }

    fn extensions(
        &self,
        ctx: &RequestContext,
        action: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        // `<set>/extensions[/<name>]`
        let (set_id, name) = if action == "List" {
            (id.rsplit_once('/').map(|(s, _)| s).unwrap_or_default(), "")
        } else {
            let (collection, name) = id.rsplit_once('/').unwrap_or_default();
            (
                collection
                    .rsplit_once('/')
                    .map(|(s, _)| s)
                    .unwrap_or_default(),
                name,
            )
        };
        let rec = self
            .set(ctx, set_id)
            .map_err(|e| CloudError::not_found(e.message).with_code("ParentResourceNotFound"))?;
        let previous = rec.body.clone();
        let display = previous["id"].as_str().unwrap_or(set_id).to_string();
        let shown = |e: &Value| {
            let n = e["name"].as_str().unwrap_or_default();
            let mut e = e.clone();
            e["id"] = json!(format!("{display}/extensions/{n}"));
            e["type"] = json!("Microsoft.Compute/virtualMachineScaleSets/extensions");
            e["properties"]["provisioningState"] = json!("Succeeded");
            if let Some(p) = e["properties"].as_object_mut() {
                p.remove("protectedSettings");
            }
            e
        };
        let mut list = previous["properties"]["virtualMachineProfile"]["extensionProfile"]
            ["extensions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let at = list.iter().position(|e| {
            e["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        });
        let missing = || {
            CloudError::not_found(format!("The extension '{name}' was not found."))
                .with_code("ResourceNotFound")
        };
        let output = match (action, at) {
            ("List", _) => {
                let value: Vec<Value> = list.iter().map(shown).collect();
                return Ok(OpOutput::json(json!({ "value": value })));
            }
            ("Get", Some(i)) => return Ok(OpOutput::json(shown(&list[i]))),
            ("Delete", None) => return Ok(OpOutput::empty(204)),
            ("Get" | "Update", None) => return Err(missing()),
            ("Delete", Some(i)) => {
                list.remove(i);
                OpOutput::empty(200)
            }
            (_, at) => {
                if previous["properties"]["virtualMachineProfile"].is_null() {
                    return Err(invalid_parameter(
                        "The scale set has no virtual machine profile.",
                    ));
                }
                let mut item = match (action, at) {
                    ("Update", Some(i)) => list[i].clone(),
                    _ => json!({}),
                };
                merge(&mut item, &input.body);
                item["name"] = at.map_or_else(|| json!(name), |i| list[i]["name"].clone());
                let status = if at.is_none() { 201 } else { 200 };
                let out = OpOutput::json_status(status, shown(&item));
                match at {
                    Some(i) => list[i] = item,
                    None => list.push(item),
                }
                out
            }
        };
        let mut body = previous.clone();
        body["properties"]["virtualMachineProfile"]["extensionProfile"]["extensions"] =
            Value::Array(list);
        self.save(ctx, rec, body)?;
        self.settle_set(ctx, &display, Some(&previous))?;
        Ok(output)
    }

    fn sizes_for_set(&self, ctx: &RequestContext, set: &str) -> Result<OpOutput, CloudError> {
        self.set(ctx, set)?;
        let value: Vec<Value> = SIZES
            .iter()
            .map(|(name, ..)| {
                json!({"resourceType": "Microsoft.Compute/virtualMachineScaleSets",
                    "sku": {"name": name, "tier": "Standard"},
                    "capacity": {"minimum": 0, "maximum": MAX_CAPACITY, "defaultCapacity": 2,
                        "scaleType": "Automatic"}})
            })
            .collect();
        Ok(OpOutput::json(json!({ "value": value })))
    }

    pub(crate) fn scale_sets(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = arm_id(&input.path);
        let (kind, action) = meta.name.split_once('_').unwrap_or((meta.name, ""));
        let parent = id.rsplit_once('/').map(|(p, _)| p).unwrap_or_default();
        match kind {
            "VirtualMachineScaleSetExtensions" => self.extensions(ctx, action, &id, &input),
            "VirtualMachineScaleSetVMs" => {
                if action == "List" {
                    let set = self.set(ctx, parent)?;
                    if input.query("$filter").is_some_and(|f| {
                        !f.eq_ignore_ascii_case("properties/latestModelApplied eq true")
                    }) {
                        return Err(invalid_parameter("MCLE does not support this $filter."));
                    }
                    let latest = input.query("$filter").is_some();
                    let view = input
                        .query("$expand")
                        .is_some_and(|v| v.eq_ignore_ascii_case("instanceView"));
                    let value: Vec<Value> = self
                        .instances(ctx, &set.id)
                        .iter()
                        .filter(|r| !latest || r.body["properties"]["latestModelApplied"] == true)
                        .map(|r| Self::instance_body(r, view))
                        .collect();
                    return Ok(OpOutput::json(json!({ "value": value })));
                }
                // `<set>/virtualMachines/<n>[/<action>]`
                let item = match action {
                    "Get" | "Delete" => id.as_str(),
                    _ => parent,
                };
                let rec =
                    self.generic
                        .engine()
                        .get(&ctx.sandbox, INSTANCE, &item.to_ascii_lowercase());
                if action == "Delete" && rec.is_none() {
                    return Ok(OpOutput::empty(204));
                }
                let rec = rec.ok_or_else(|| instance_not_found(item))?;
                match action {
                    "Get" => {
                        let view = input
                            .query("$expand")
                            .is_some_and(|v| v.eq_ignore_ascii_case("instanceView"));
                        Ok(OpOutput::json(Self::instance_body(&rec, view)))
                    }
                    "GetInstanceView" => Ok(OpOutput::json(Self::instance_statuses(&rec.body))),
                    "Delete" => {
                        let set = item
                            .to_ascii_lowercase()
                            .rsplit_once("/virtualmachines/")
                            .map(|(s, _)| s.to_string())
                            .unwrap_or_default();
                        self.delete_instances(ctx, &set, vec![rec])?;
                        Ok(OpOutput::empty(200))
                    }
                    _ => {
                        if input
                            .query("hibernate")
                            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
                        {
                            return Err(CloudError::invalid("MCLE does not support hibernation.")
                                .with_code("OperationNotAllowed"));
                        }
                        self.power_instances(ctx, action, vec![rec])?;
                        Ok(self.accepted(ctx, item))
                    }
                }
            }
            _ => match (action, meta.crud) {
                (_, Some(binding)) => self.set_crud(ctx, meta, binding.verb, &id, input),
                ("ListByLocation", None) => self.sets_by_location(ctx, &input),
                ("GetInstanceView", None) => {
                    let set = self.set(ctx, parent)?;
                    Ok(OpOutput::json(self.set_view(ctx, &set.id)))
                }
                ("ListSkus", None) => self.sizes_for_set(ctx, parent),
                ("DeleteInstances", None) => {
                    let set = self.set(ctx, parent)?;
                    let gone = self.chosen(ctx, &set.id, &input, true)?;
                    self.delete_instances(ctx, &set.id, gone)?;
                    Ok(self.accepted(ctx, parent))
                }
                ("UpdateInstances", None) => {
                    let set = self.set(ctx, parent)?;
                    for rec in self.chosen(ctx, &set.id, &input, true)? {
                        let mut body = rec.body.clone();
                        apply_model(&set.body, &mut body);
                        self.save(ctx, rec, body)?;
                    }
                    Ok(self.accepted(ctx, parent))
                }
                _ => {
                    if input
                        .query("hibernate")
                        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
                    {
                        return Err(CloudError::invalid("MCLE does not support hibernation.")
                            .with_code("OperationNotAllowed"));
                    }
                    let set = self.set(ctx, parent)?;
                    let chosen = self.chosen(ctx, &set.id, &input, false)?;
                    self.power_instances(ctx, action, chosen)?;
                    Ok(self.accepted(ctx, parent))
                }
            },
        }
    }

    /// Removes instances and lowers the capacity by as many.
    fn delete_instances(
        &self,
        ctx: &RequestContext,
        set: &str,
        gone: Vec<CrudRecord>,
    ) -> Result<(), CloudError> {
        for rec in &gone {
            self.generic
                .engine()
                .delete(&ctx.sandbox, INSTANCE, &rec.id);
        }
        let rec = self.set(ctx, set)?;
        let mut body = rec.body.clone();
        body["sku"]["capacity"] = json!(self.instances(ctx, set).len());
        self.save(ctx, rec, body)
    }

    fn sets_by_location(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sub = input
            .param("subscriptionId")
            .ok_or_else(|| CloudError::invalid("missing subscription"))?;
        let location = input.param("location").unwrap_or_default().to_string();
        let prefix = format!("/subscriptions/{sub}/").to_ascii_lowercase();
        let value: Vec<Value> = self
            .generic
            .engine()
            .list(&ctx.sandbox, SET, &prefix)
            .into_iter()
            .filter(|r| {
                r.body["location"]
                    .as_str()
                    .is_some_and(|l| l.eq_ignore_ascii_case(&location))
            })
            .map(|r| r.body)
            .collect();
        Ok(OpOutput::json(json!({ "value": value })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_name_suffixes() {
        assert_eq!(suffix(0), "000000");
        assert_eq!(suffix(37), "000011");
    }
}
