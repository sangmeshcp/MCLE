//! Custom images, console histories, secondary private IPs, VCN CIDR changes, and instance
//! configurations with the pools that launch from them. Instances are records, so a pool
//! reaches the state it was asked for at once.

use crate::{
    Core, CONSOLE_HISTORY, IMAGE, INSTANCE, INSTANCE_CONFIGURATION, INSTANCE_POOL, KINDS, NSG,
    PRIVATE_IP, SUBNET, VCN, VNIC, VNIC_ATTACHMENT,
};
use mcle_cloud_oci::ocid::{self, defaults, invalid, one, Ocids, WORK_REQUEST};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

/// The instance ids of a pool, kept on its record and never rendered.
const MEMBERS: &str = "x-mcle-instances";

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn shown(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove(MEMBERS);
    }
    v
}

fn members(pool: &Value) -> Vec<String> {
    pool[MEMBERS]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

impl Core {
    fn create_image(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = obj(&input.body);
        let instance = match input.body["instanceId"].as_str() {
            Some(id) => Some(self.require(ctx, INSTANCE, id)?),
            None if input.body["imageSourceDetails"].is_object() => None,
            None => return Err(invalid("instanceId or imageSourceDetails is required")),
        };
        b.remove("imageSourceDetails");
        b.remove("instanceId");
        let base = instance
            .as_ref()
            .map(|i| i["imageId"].clone())
            .unwrap_or(Value::Null);
        let platform = self.image(ctx, base.as_str().unwrap_or_default()).ok();
        let of = |f: &str, d: &str| platform.as_ref().map_or_else(|| json!(d), |p| p[f].clone());
        defaults(
            &mut b,
            json!({
                "displayName": format!("image{}", self.ocids.now().replace([':', '-', '.'], "")),
                "baseImageId": base,
                "operatingSystem": of("operatingSystem", "Custom"),
                "operatingSystemVersion": of("operatingSystemVersion", "Custom"),
                "launchMode": "PARAVIRTUALIZED",
                "createImageAllowed": true,
                "sizeInMBs": 47694,
                "billableSizeInGBs": 3,
                "listingType": "NONE",
            }),
        );
        let image = self.ocids.create(ctx, &KINDS[IMAGE], b)?;
        let wr = self
            .ocids
            .work_request(ctx, &KINDS[IMAGE], "CREATED", &image)?;
        Ok(one(image).with_header(WORK_REQUEST, wr))
    }

    fn capture_console(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let instance = self.require(ctx, INSTANCE, str_of(&input.body, "instanceId"))?;
        let mut b = obj(&input.body);
        defaults(
            &mut b,
            json!({
                "displayName": "consolehistory",
                "compartmentId": instance["compartmentId"],
                "availabilityDomain": instance["availabilityDomain"],
            }),
        );
        self.ocids.create(ctx, &KINDS[CONSOLE_HISTORY], b).map(one)
    }

    fn create_private_ip(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let vnic = self.require(ctx, VNIC, str_of(&input.body, "vnicId"))?;
        let subnet = self.require(ctx, SUBNET, str_of(&vnic, "subnetId"))?;
        let used: Vec<Value> = self
            .ocids
            .all(ctx, &KINDS[PRIVATE_IP], None)
            .into_iter()
            .filter(|p| p["subnetId"] == subnet["id"])
            .collect();
        let taken = |ip: &str| used.iter().any(|p| p["ipAddress"] == ip);
        let ip = match input.body["ipAddress"].as_str() {
            Some(ip) if taken(ip) => {
                return Err(ocid::conflict(format!("The address {ip} is in use")))
            }
            Some(ip) => ip.to_string(),
            None => (2..1 << 16)
                .map(|n| crate::compute::nth_ip(str_of(&subnet, "cidrBlock"), n))
                .find(|ip| !taken(ip))
                .ok_or_else(|| ocid::conflict("The subnet has no free address"))?,
        };
        let mut b = obj(&input.body);
        b.insert("ipAddress".into(), json!(ip));
        b.insert("isPrimary".into(), json!(false));
        b.insert("subnetId".into(), subnet["id"].clone());
        b.insert("compartmentId".into(), vnic["compartmentId"].clone());
        b.insert(
            "availabilityDomain".into(),
            vnic["availabilityDomain"].clone(),
        );
        defaults(&mut b, json!({"displayName": "privateip", "vlanId": null}));
        self.ocids.create(ctx, &KINDS[PRIVATE_IP], b).map(one)
    }

    fn change_cidr(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("vcnId").unwrap_or_default();
        let body = &input.body;
        let subnets: Vec<String> = self
            .ocids
            .all(ctx, &KINDS[SUBNET], None)
            .into_iter()
            .filter(|s| s["vcnId"] == id)
            .map(|s| str_of(&s, "cidrBlock").to_string())
            .collect();
        let (vcn, ()) = self.ocids.modify(ctx, &KINDS[VCN], id, |v| {
            let mut blocks = v["cidrBlocks"].as_array().cloned().unwrap_or_default();
            let (old, new) = match op {
                "AddVcnCidr" => (None, Some(str_of(body, "cidrBlock"))),
                "RemoveVcnCidr" => (Some(str_of(body, "cidrBlock")), None),
                _ => (
                    Some(str_of(body, "originalCidrBlock")),
                    Some(str_of(body, "newCidrBlock")),
                ),
            };
            if new.is_some_and(|n| n.is_empty() || blocks.iter().any(|b| b == n)) {
                return Err(invalid(
                    "A CIDR block is required that the VCN does not have",
                ));
            }
            if let Some(old) = old {
                if !blocks.iter().any(|b| b == old) {
                    return Err(invalid(format!("The VCN has no CIDR block {old}")));
                }
                let covered = |s: &String| crate::compute::contains(old, s);
                let kept = |s: &String| new.is_some_and(|n| crate::compute::contains(n, s));
                if subnets.iter().any(|s| covered(s) && !kept(s)) {
                    return Err(ocid::conflict("A subnet uses the CIDR block"));
                }
                if new.is_none() && blocks.len() == 1 {
                    return Err(invalid("A VCN needs a CIDR block"));
                }
                blocks.retain(|b| b != old);
            }
            if let Some(new) = new {
                blocks.push(json!(new));
            }
            v["cidrBlock"] = blocks[0].clone();
            v["cidrBlocks"] = json!(blocks);
            Ok(())
        })?;
        let wr = self.ocids.work_request(ctx, &KINDS[VCN], "UPDATED", &vcn)?;
        Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
    }

    fn nsg_vnics(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let id = input.param("networkSecurityGroupId").unwrap_or_default();
        self.require(ctx, NSG, id)?;
        let attachments = self.ocids.all(ctx, &KINDS[VNIC_ATTACHMENT], None);
        let vnics: Vec<Value> = self
            .ocids
            .all(ctx, &KINDS[VNIC], None)
            .into_iter()
            .filter(|v| {
                v["nsgIds"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|n| n == id))
            })
            .map(|v| {
                let attached = attachments.iter().find(|a| a["vnicId"] == v["id"]);
                json!({
                    "vnicId": v["id"],
                    "resourceId": attached.map(|a| a["instanceId"].clone()),
                    "timeAssociated": v["timeCreated"],
                })
            })
            .collect();
        Ok(OpOutput::json(json!(vnics)))
    }

    fn create_configuration(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut b = obj(&input.body);
        b.remove("source");
        if let Some(Value::String(id)) = b.remove("instanceId") {
            let i = self.require(ctx, INSTANCE, &id)?;
            b.insert(
                "instanceDetails".into(),
                json!({"instanceType": "compute", "launchDetails": {
                    "compartmentId": i["compartmentId"],
                    "shape": i["shape"],
                    "shapeConfig": i["shapeConfig"],
                    "sourceDetails": i["sourceDetails"],
                    "metadata": i["metadata"],
                }}),
            );
        }
        if !b.get("instanceDetails").is_some_and(Value::is_object) {
            return Err(invalid("instanceDetails or instanceId is required"));
        }
        defaults(
            &mut b,
            json!({"displayName": "instanceconfiguration", "deferredFields": []}),
        );
        self.ocids
            .create(ctx, &KINDS[INSTANCE_CONFIGURATION], b)
            .map(one)
    }

    /// Launches from a configuration's details, overridden by `over` and `placement`.
    fn launch_from(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        configuration: &str,
        over: &Value,
        placement: &Value,
        compartment: Option<&Value>,
    ) -> Result<Value, CloudError> {
        let c = self.require(ctx, INSTANCE_CONFIGURATION, configuration)?;
        let mut launch = obj(&c["instanceDetails"]["launchDetails"]);
        launch.extend(obj(&over["launchDetails"]));
        if let Some(id) = compartment {
            launch.insert("compartmentId".into(), id.clone());
        }
        if launch.get("compartmentId").is_none_or(Value::is_null) {
            launch.insert("compartmentId".into(), c["compartmentId"].clone());
        }
        let mut vnic = obj(launch.get("createVnicDetails").unwrap_or(&Value::Null));
        if let Some(subnet) = placement["primarySubnetId"]
            .as_str()
            .or_else(|| placement["primaryVnicSubnets"]["subnetId"].as_str())
        {
            vnic.insert("subnetId".into(), json!(subnet));
        }
        launch.insert("createVnicDetails".into(), Value::Object(vnic));
        if let Some(ad) = placement["availabilityDomain"].as_str() {
            launch.insert("availabilityDomain".into(), json!(ad));
        }
        if let Some(fd) = placement["faultDomains"][0].as_str() {
            launch.insert("faultDomain".into(), json!(fd));
        }
        let mut one_launch = input.clone();
        one_launch.body = Value::Object(launch);
        let out = self.launch(ctx, &one_launch)?;
        match out.body {
            Body::Json(v) => Ok(v),
            _ => Err(CloudError::internal("launch returned no instance")),
        }
    }

    /// Launches or terminates instances until the pool holds `size` of them.
    fn resize(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        pool: &Value,
    ) -> Result<Vec<String>, CloudError> {
        let size = pool["size"]
            .as_u64()
            .filter(|n| *n <= 50)
            .ok_or_else(|| invalid("size must be between 0 and 50"))? as usize;
        let mut ids = members(pool);
        ids.retain(|id| self.require(ctx, INSTANCE, id).is_ok());
        let places = pool["placementConfigurations"]
            .as_array()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| invalid("placementConfigurations is required"))?;
        while ids.len() < size {
            let instance = self.launch_from(
                ctx,
                input,
                str_of(pool, "instanceConfigurationId"),
                &Value::Null,
                &places[ids.len() % places.len()],
                Some(&pool["compartmentId"]),
            )?;
            ids.push(str_of(&instance, "id").to_string());
        }
        while ids.len() > size {
            if let Some(id) = ids.pop() {
                self.terminate_instance(ctx, input, &id)?;
            }
        }
        Ok(ids)
    }

    fn terminate_instance(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        id: &str,
    ) -> Result<(), CloudError> {
        let mut one_terminate = input.clone();
        one_terminate.path_params = vec![("instanceId".into(), id.into())];
        one_terminate.query.clear();
        self.terminate(ctx, &one_terminate).map(|_| ())
    }

    fn save_pool(&self, ctx: &RequestContext, pool: Value) -> Result<Value, CloudError> {
        let id = str_of(&pool, "id").to_string();
        let rec = self
            .ocids
            .record(ctx, &KINDS[INSTANCE_POOL], &id)
            .ok_or_else(|| ocid::not_found("InstancePool", &id))?;
        self.ocids.put(ctx, rec, pool)
    }

    fn create_pool(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = obj(&input.body);
        if b.get("loadBalancers")
            .and_then(Value::as_array)
            .is_some_and(|l| !l.is_empty())
        {
            return Err(invalid(
                "MCLE does not support load balancer attachments on instance pools",
            ));
        }
        b.insert("loadBalancers".into(), json!([]));
        defaults(
            &mut b,
            json!({"displayName": "instancepool", "instanceDisplayNameFormatter": null, "instanceHostnameFormatter": null}),
        );
        self.require(
            ctx,
            INSTANCE_CONFIGURATION,
            b.get("instanceConfigurationId")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )?;
        b.insert("lifecycleState".into(), json!("RUNNING"));
        let mut pool = self.ocids.create(ctx, &KINDS[INSTANCE_POOL], b)?;
        match self.resize(ctx, input, &pool) {
            Ok(ids) => pool[MEMBERS] = json!(ids),
            Err(e) => {
                let id = str_of(&pool, "id").to_string();
                self.ocids.delete(ctx, &KINDS[INSTANCE_POOL], &id)?;
                return Err(e);
            }
        }
        self.save_pool(ctx, pool).map(|p| one(shown(p)))
    }

    fn pool_instance(&self, ctx: &RequestContext, pool: &Value, instance: &Value) -> Value {
        json!({
            "id": instance["id"],
            "instanceId": instance["id"],
            "instancePoolId": pool["id"],
            "instanceConfigurationId": pool["instanceConfigurationId"],
            "compartmentId": instance["compartmentId"],
            "displayName": instance["displayName"],
            "availabilityDomain": instance["availabilityDomain"],
            "faultDomain": instance["faultDomain"],
            "state": instance["lifecycleState"],
            "lifecycleState": "ACTIVE",
            "shape": instance["shape"],
            "region": Ocids::region(ctx),
            "timeCreated": instance["timeCreated"],
            "loadBalancerBackends": [],
        })
    }

    fn pool_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("instancePoolId").unwrap_or_default();
        let mut pool = self.require(ctx, INSTANCE_POOL, id)?;
        let member = |i: &str| {
            if members(&pool).iter().any(|m| m == i) {
                self.require(ctx, INSTANCE, i)
            } else {
                Err(ocid::not_found("Instance", i))
            }
        };
        match op {
            "GetInstancePool" => Ok(one(shown(pool))),
            "ListInstancePoolInstances" => {
                let list: Vec<Value> = members(&pool)
                    .iter()
                    .filter_map(|i| self.require(ctx, INSTANCE, i).ok())
                    .map(|i| self.pool_instance(ctx, &pool, &i))
                    .collect();
                Ok(OpOutput::json(json!(list)))
            }
            "GetInstancePoolInstance" => {
                let i = member(input.param("instanceId").unwrap_or_default())?;
                Ok(one(self.pool_instance(ctx, &pool, &i)))
            }
            "AttachInstancePoolInstance" => {
                let i = self.require(ctx, INSTANCE, str_of(&input.body, "instanceId"))?;
                let mut ids = members(&pool);
                if ids.iter().any(|m| i["id"] == m.as_str()) {
                    return Err(ocid::conflict("The instance is already in the pool"));
                }
                ids.push(str_of(&i, "id").to_string());
                pool["size"] = json!(ids.len());
                pool[MEMBERS] = json!(ids);
                let pool = self.save_pool(ctx, pool)?;
                Ok(one(self.pool_instance(ctx, &pool, &i)))
            }
            "DetachInstancePoolInstance" => {
                let i = member(str_of(&input.body, "instanceId"))?;
                let target = str_of(&i, "id");
                let mut ids = members(&pool);
                ids.retain(|m| m != target);
                if input.body["isDecrementSize"] != false {
                    pool["size"] = json!(ids.len());
                }
                pool[MEMBERS] = json!(ids);
                if input.body["isAutoTerminate"] == true {
                    self.terminate_instance(ctx, input, target)?;
                }
                pool[MEMBERS] = json!(self.resize(ctx, input, &pool)?);
                self.save_pool(ctx, pool)?;
                Ok(OpOutput::empty(200))
            }
            "UpdateInstancePool" => {
                for f in [
                    "displayName",
                    "size",
                    "instanceConfigurationId",
                    "placementConfigurations",
                    "freeformTags",
                    "definedTags",
                ] {
                    if !input.body[f].is_null() {
                        pool[f] = input.body[f].clone();
                    }
                }
                self.require(
                    ctx,
                    INSTANCE_CONFIGURATION,
                    str_of(&pool, "instanceConfigurationId"),
                )?;
                pool[MEMBERS] = json!(self.resize(ctx, input, &pool)?);
                self.save_pool(ctx, pool).map(|p| one(shown(p)))
            }
            "TerminateInstancePool" => {
                pool["size"] = json!(0);
                self.resize(ctx, input, &pool)?;
                self.ocids.delete(ctx, &KINDS[INSTANCE_POOL], id)?;
                Ok(OpOutput::empty(204))
            }
            _ => {
                let (pool_state, instance_state) = match op {
                    "StopInstancePool" | "SoftstopInstancePool" => ("STOPPED", "STOPPED"),
                    _ => ("RUNNING", "RUNNING"),
                };
                for i in members(&pool) {
                    self.ocids.update(
                        ctx,
                        &KINDS[INSTANCE],
                        &i,
                        &json!({"lifecycleState": instance_state}),
                    )?;
                }
                pool["lifecycleState"] = json!(pool_state);
                self.save_pool(ctx, pool).map(|p| one(shown(p)))
            }
        }
    }

    /// The operations of this module; `None` for everything else.
    pub(crate) fn extended(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        Some(match op {
            "CreateImage" => self.create_image(ctx, input),
            "CaptureConsoleHistory" => self.capture_console(ctx, input),
            "GetConsoleHistoryContent" => {
                let id = input.param("instanceConsoleHistoryId").unwrap_or_default();
                self.require(ctx, CONSOLE_HISTORY, id).map(|_| {
                    let mut out = OpOutput::empty(200);
                    out.body = Body::Bytes {
                        content_type: "text/plain".into(),
                        data: b"MCLE: instances are records and have no console output.\n"
                            .to_vec()
                            .into(),
                    };
                    out
                })
            }
            "CreatePrivateIp" => self.create_private_ip(ctx, input),
            "DeletePrivateIp" => {
                let id = input.param("privateIpId").unwrap_or_default();
                self.require(ctx, PRIVATE_IP, id).and_then(|p| {
                    if p["isPrimary"] == true {
                        return Err(ocid::conflict("A primary private IP cannot be deleted"));
                    }
                    self.ocids.delete(ctx, &KINDS[PRIVATE_IP], id)?;
                    Ok(OpOutput::empty(204))
                })
            }
            "AddVcnCidr" | "RemoveVcnCidr" | "ModifyVcnCidr" => self.change_cidr(ctx, op, input),
            "ListNetworkSecurityGroupVnics" => self.nsg_vnics(ctx, input),
            "CreateInstanceConfiguration" => self.create_configuration(ctx, input),
            "LaunchInstanceConfiguration" => self
                .launch_from(
                    ctx,
                    input,
                    input.param("instanceConfigurationId").unwrap_or_default(),
                    &input.body,
                    &Value::Null,
                    None,
                )
                .map(one),
            "CreateInstancePool" => self.create_pool(ctx, input),
            "ListInstancePools" => {
                let list = self.ocids.list(ctx, &KINDS[INSTANCE_POOL], input);
                Ok(OpOutput::json(json!(list
                    .into_iter()
                    .map(shown)
                    .collect::<Vec<_>>())))
            }
            "ChangeInstancePoolCompartment" => return None,
            _ if op.contains("InstancePool") => self.pool_op(ctx, op, input),
            _ => return None,
        })
    }
}
