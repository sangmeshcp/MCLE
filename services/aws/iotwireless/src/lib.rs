#![forbid(unsafe_code)]
//! IoT Wireless: destinations, profiles, LoRaWAN devices and gateways, as records. There is no
//! radio network.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::targets;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Wireless {
        host: host.clone(),
        records: Store::new(host.state.clone(), "iotwireless"),
        lock: Mutex::new(()),
    })
}

struct Wireless {
    host: Host,
    /// Keys are `{account}/{region}/{kind}/{id}`.
    records: Store<Value>,
    lock: Mutex<()>,
}

struct Kind {
    /// The ARN resource type.
    arn: &'static str,
    list: &'static str,
    /// Members a create request sets.
    members: &'static [&'static str],
    required: &'static [&'static str],
}

const DESTINATION: Kind = Kind {
    arn: "Destination",
    list: "DestinationList",
    members: &[
        "Name",
        "Expression",
        "ExpressionType",
        "Description",
        "RoleArn",
    ],
    required: &["Name", "Expression", "ExpressionType", "RoleArn"],
};

const DEVICE_PROFILE: Kind = Kind {
    arn: "DeviceProfile",
    list: "DeviceProfileList",
    members: &["Name", "LoRaWAN"],
    required: &[],
};

const SERVICE_PROFILE: Kind = Kind {
    arn: "ServiceProfile",
    list: "ServiceProfileList",
    members: &["Name", "LoRaWAN"],
    required: &[],
};

const DEVICE: Kind = Kind {
    arn: "WirelessDevice",
    list: "WirelessDeviceList",
    members: &[
        "Type",
        "Name",
        "Description",
        "DestinationName",
        "LoRaWAN",
        "Positioning",
    ],
    required: &["Type", "DestinationName", "LoRaWAN"],
};

const GATEWAY: Kind = Kind {
    arn: "WirelessGateway",
    list: "WirelessGatewayList",
    members: &["Name", "Description", "LoRaWAN"],
    required: &["LoRaWAN"],
};

const KINDS: [&Kind; 5] = [
    &DESTINATION,
    &DEVICE_PROFILE,
    &SERVICE_PROFILE,
    &DEVICE,
    &GATEWAY,
];

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message.into()).with_code("ConflictException")
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

struct Place {
    sb: SandboxId,
    prefix: String,
    arn: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.as_str(), region.as_str()),
            _ => ("000000000000", "us-east-1"),
        };
        Place {
            sb: ctx.sandbox.clone(),
            prefix: format!("{account}/{region}"),
            arn: format!("arn:aws:iotwireless:{region}:{account}"),
        }
    }

    fn key(&self, kind: &Kind, id: &str) -> String {
        format!("{}/{}/{id}", self.prefix, kind.arn)
    }
}

fn view(record: &Value) -> Value {
    let mut out = record.clone();
    if let Some(m) = out.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    out
}

fn tag_list(given: &Value, into: &mut Map<String, Value>) -> Result<(), CloudError> {
    for t in given.as_array().into_iter().flatten() {
        let key = t["Key"]
            .as_str()
            .ok_or_else(|| invalid("A tag needs a Key"))?;
        into.insert(key.into(), json!(text(&t["Value"])));
    }
    if into.len() > 200 {
        return Err(CloudError::invalid("A resource takes up to 200 tags")
            .with_code("TooManyTagsException"));
    }
    Ok(())
}

impl Wireless {
    fn all(&self, p: &Place, kind: &Kind) -> Vec<Value> {
        self.records
            .list(&p.sb, &p.key(kind, ""))
            .into_iter()
            .map(|(_, r)| r)
            .collect()
    }

    fn load(&self, p: &Place, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        self.records
            .get(&p.sb, &p.key(kind, id))
            .ok_or_else(|| missing(format!("{} {id} was not found", kind.arn)))
    }

    /// A destination is keyed by its name, everything else by its id.
    fn save(&self, p: &Place, kind: &Kind, record: &Value) -> Result<(), CloudError> {
        let id = if kind.arn == DESTINATION.arn {
            text(&record["Name"])
        } else {
            text(&record["Id"])
        };
        self.records.put(&p.sb, &p.key(kind, id), record)
    }

    /// What a device's or destination's references point at must exist.
    fn references(&self, p: &Place, record: &Value) -> Result<(), CloudError> {
        if let Some(name) = record["DestinationName"].as_str() {
            self.load(p, &DESTINATION, name)?;
        }
        for (member, kind) in [
            ("DeviceProfileId", &DEVICE_PROFILE),
            ("ServiceProfileId", &SERVICE_PROFILE),
        ] {
            if let Some(id) = record["LoRaWAN"][member].as_str() {
                self.load(p, kind, id)?;
            }
        }
        Ok(())
    }

    fn create(&self, p: &Place, kind: &Kind, b: &Value) -> Result<Value, CloudError> {
        for m in kind.required {
            if b[*m].is_null() {
                return Err(invalid(format!("{m} is required")));
            }
        }
        if kind.arn == DEVICE.arn {
            if b["Type"] != "LoRaWAN" {
                return Err(invalid("MCLE supports only LoRaWAN devices"));
            }
            let eui = &b["LoRaWAN"]["DevEui"];
            if !eui.is_null()
                && self
                    .all(p, kind)
                    .iter()
                    .any(|d| d["LoRaWAN"]["DevEui"] == *eui)
            {
                return Err(conflict("A device with this DevEui already exists"));
            }
        }
        let token = b["ClientRequestToken"].as_str();
        if let Some(token) = token {
            if let Some(made) = self.all(p, kind).iter().find(|r| r["_token"] == token) {
                return Ok(Self::made(kind, made));
            }
        }
        let id = self.host.ids.uuid().to_string();
        let arn_id = if kind.arn == DESTINATION.arn {
            text(&b["Name"])
        } else {
            &id
        };
        if kind.arn == DESTINATION.arn && self.load(p, kind, arn_id).is_ok() {
            return Err(conflict(format!("Destination {arn_id} already exists")));
        }
        let mut tags = Map::new();
        tag_list(&b["Tags"], &mut tags)?;
        let mut record = json!({
            "Arn": format!("{}:{}/{arn_id}", p.arn, kind.arn),
            "_tags": tags,
            "_token": token,
        });
        if kind.arn != DESTINATION.arn {
            record["Id"] = json!(id);
        }
        for m in kind.members {
            if !b[*m].is_null() {
                record[*m] = b[*m].clone();
            }
        }
        self.references(p, &record)?;
        self.save(p, kind, &record)?;
        Ok(Self::made(kind, &record))
    }

    fn made(kind: &Kind, record: &Value) -> Value {
        if kind.arn == DESTINATION.arn {
            json!({"Arn": record["Arn"], "Name": record["Name"]})
        } else {
            json!({"Arn": record["Arn"], "Id": record["Id"]})
        }
    }

    /// Devices and gateways are also found by their EUI or thing name.
    fn find(&self, p: &Place, kind: &Kind, input: &OpInput, id: &str) -> Result<Value, CloudError> {
        let pick: fn(&Value) -> &Value = match input.query("identifierType") {
            None | Some("WirelessDeviceId" | "WirelessGatewayId") => return self.load(p, kind, id),
            Some("DevEui") => |r| &r["LoRaWAN"]["DevEui"],
            Some("GatewayEui") => |r| &r["LoRaWAN"]["GatewayEui"],
            Some("ThingName") => |r| &r["ThingName"],
            Some(other) => return Err(invalid(format!("MCLE cannot look up by {other}"))),
        };
        self.all(p, kind)
            .into_iter()
            .find(|r| *pick(r) == id)
            .ok_or_else(|| missing(format!("{} {id} was not found", kind.arn)))
    }

    fn list(&self, p: &Place, kind: &Kind, input: &OpInput) -> Result<Value, CloudError> {
        let mut found: Vec<Value> = self.all(p, kind).iter().map(view).collect();
        for (query, member) in [
            ("destinationName", "/DestinationName"),
            ("deviceProfileId", "/LoRaWAN/DeviceProfileId"),
            ("serviceProfileId", "/LoRaWAN/ServiceProfileId"),
            ("wirelessDeviceType", "/Type"),
        ] {
            if let Some(want) = input.query(query) {
                found.retain(|r| r.pointer(member).is_some_and(|v| v == want));
            }
        }
        if input.query("fuotaTaskId").is_some() || input.query("multicastGroupId").is_some() {
            found.clear();
        }
        let size = match input.query("maxResults") {
            None => 100,
            Some(n) => n
                .parse()
                .ok()
                .filter(|n| (1..=250).contains(n))
                .ok_or_else(|| invalid("maxResults must be from 1 to 250"))?,
        };
        let start: usize = match input.query("nextToken") {
            None => 0,
            Some(t) => t.parse().map_err(|_| invalid("Invalid nextToken"))?,
        };
        let total = found.len();
        let page: Vec<Value> = found.into_iter().skip(start).take(size).collect();
        let end = start + page.len();
        let mut out = json!({ kind.list: page });
        if end < total {
            out["NextToken"] = json!(end.to_string());
        }
        Ok(out)
    }

    /// A destination in use by a device, or a profile named by one, stays.
    fn delete(&self, p: &Place, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        self.load(p, kind, id)?;
        let member = match kind.arn {
            "Destination" => Some("/DestinationName"),
            "DeviceProfile" => Some("/LoRaWAN/DeviceProfileId"),
            "ServiceProfile" => Some("/LoRaWAN/ServiceProfileId"),
            _ => None,
        };
        if member.is_some_and(|m| {
            self.all(p, &DEVICE)
                .iter()
                .any(|d| d.pointer(m).is_some_and(|v| v == id))
        }) {
            return Err(conflict(format!("{} {id} is in use", kind.arn)));
        }
        self.records.delete(&p.sb, &p.key(kind, id));
        Ok(json!({}))
    }

    fn tagged(&self, p: &Place, arn: &str) -> Result<(&'static Kind, Value), CloudError> {
        let found = arn
            .strip_prefix(&format!("{}:", p.arn))
            .and_then(|tail| tail.split_once('/'))
            .and_then(|(t, id)| {
                let kind = KINDS.iter().find(|k| k.arn == t)?;
                Some((*kind, self.load(p, kind, id).ok()?))
            });
        found.ok_or_else(|| missing(format!("{arn} was not found")))
    }

    fn call(&self, p: &Place, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let b = &input.body;
        let param =
            |name: &str| mcle_sdk::util::percent_decode(input.param(name).unwrap_or_default());
        let id = [param("Id"), param("Identifier"), param("Name")]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let kind = || {
            KINDS
                .iter()
                .find(|k| op.ends_with(k.arn) || op.ends_with(&format!("{}s", k.arn)))
                .copied()
                .ok_or_else(|| CloudError::not_implemented("iotwireless", op))
        };
        Ok(match op {
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                let arn = input.query("resourceArn").unwrap_or_default();
                let (kind, mut record) = self.tagged(p, arn)?;
                let mut tags = record["_tags"].as_object().cloned().unwrap_or_default();
                match op {
                    "ListTagsForResource" => {
                        let list: Vec<Value> = tags
                            .iter()
                            .map(|(k, v)| json!({"Key": k, "Value": v}))
                            .collect();
                        return Ok(json!({"Tags": list}));
                    }
                    "TagResource" => tag_list(&b["Tags"], &mut tags)?,
                    _ => {
                        for (k, v) in &input.query {
                            if k == "tagKeys" {
                                tags.remove(v);
                            }
                        }
                    }
                }
                record["_tags"] = Value::Object(tags);
                self.save(p, kind, &record)?;
                json!({})
            }
            _ if op.starts_with("Create") => self.create(p, kind()?, b)?,
            _ if op.starts_with("List") => self.list(p, kind()?, input)?,
            _ if op.starts_with("Delete") => self.delete(p, kind()?, &id)?,
            "GetWirelessGatewayCertificate" => {
                let record = self.load(p, &GATEWAY, &id)?;
                if record["_certificate"].is_null() {
                    return Err(missing("The gateway has no certificate"));
                }
                json!({"IotCertificateId": record["_certificate"]})
            }
            _ if op.starts_with("Get") => view(&self.find(p, kind()?, input, &id)?),
            "UpdateDestination" | "UpdateWirelessDevice" | "UpdateWirelessGateway" => {
                let kind = kind()?;
                let mut record = self.load(p, kind, &id)?;
                let allowed: &[&str] = match op {
                    "UpdateDestination" => {
                        &["Expression", "ExpressionType", "Description", "RoleArn"]
                    }
                    "UpdateWirelessDevice" => &[
                        "Id",
                        "Name",
                        "Description",
                        "DestinationName",
                        "LoRaWAN",
                        "Positioning",
                    ],
                    _ => &[
                        "Id",
                        "Name",
                        "Description",
                        "JoinEuiFilters",
                        "NetIdFilters",
                        "MaxEirp",
                    ],
                };
                let given = b.as_object().cloned().unwrap_or_default();
                if let Some(other) = given.keys().find(|k| !allowed.contains(&k.as_str())) {
                    return Err(invalid(format!("MCLE cannot update {other}")));
                }
                for (member, value) in given {
                    match member.as_str() {
                        "Id" => {}
                        "JoinEuiFilters" | "NetIdFilters" | "MaxEirp" => {
                            record["LoRaWAN"][member] = value;
                        }
                        "LoRaWAN" => {
                            for (k, v) in value.as_object().into_iter().flatten() {
                                if k != "DeviceProfileId" && k != "ServiceProfileId" {
                                    return Err(invalid(format!("MCLE cannot update LoRaWAN.{k}")));
                                }
                                record["LoRaWAN"][k] = v.clone();
                            }
                        }
                        _ => record[member] = value,
                    }
                }
                self.references(p, &record)?;
                self.save(p, kind, &record)?;
                json!({})
            }
            "AssociateWirelessGatewayWithCertificate"
            | "DisassociateWirelessGatewayFromCertificate" => {
                let mut record = self.load(p, &GATEWAY, &id)?;
                record["_certificate"] = b["IotCertificateId"].clone();
                self.save(p, &GATEWAY, &record)?;
                match record["_certificate"].as_str() {
                    Some(c) => json!({"IotCertificateId": c}),
                    None => json!({}),
                }
            }
            "AssociateWirelessDeviceWithThing"
            | "DisassociateWirelessDeviceFromThing"
            | "AssociateWirelessGatewayWithThing"
            | "DisassociateWirelessGatewayFromThing" => {
                let kind = if op.contains("Device") {
                    &DEVICE
                } else {
                    &GATEWAY
                };
                let mut record = self.load(p, kind, &id)?;
                match b["ThingArn"].as_str() {
                    Some(arn) => {
                        record["ThingArn"] = json!(arn);
                        record["ThingName"] = json!(arn.rsplit('/').next());
                    }
                    None => {
                        if let Some(m) = record.as_object_mut() {
                            m.remove("ThingArn");
                            m.remove("ThingName");
                        }
                    }
                }
                self.save(p, kind, &record)?;
                json!({})
            }
            other => return Err(CloudError::not_implemented("iotwireless", other)),
        })
    }

    /// The thing or certificate another service holds must exist, as the caller sees it.
    async fn exists(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        arn: &str,
        param: (&str, &str),
    ) -> Result<(), CloudError> {
        let mut call = targets::Call::new("iot", op, Value::Null);
        call.path.push((param.0.into(), param.1.into()));
        let who = targets::As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: targets::resource_id(arn),
            depth: 1,
        };
        match targets::invoke(&self.host, who, arn, call).await {
            Ok(out) if targets::undelivered(&out).is_none() => Ok(()),
            _ => Err(missing(format!("{} was not found", param.1))),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Wireless {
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
        let p = Place::of(ctx);
        let b = &input.body;
        if let Some(role) = b["RoleArn"].as_str() {
            targets::pass_role(&self.host, ctx, role, "iotwireless.amazonaws.com").await?;
        }
        if meta.name.ends_with("WithThing") {
            let arn = text(&b["ThingArn"]);
            let name = arn
                .rsplit_once(":thing/")
                .ok_or_else(|| invalid("ThingArn must be a thing ARN"))?
                .1;
            self.exists(ctx, "DescribeThing", arn, ("thingName", name))
                .await?;
        }
        if meta.name == "AssociateWirelessGatewayWithCertificate" {
            let id = b["IotCertificateId"]
                .as_str()
                .ok_or_else(|| invalid("IotCertificateId is required"))?;
            let arn = format!("{}:cert/{id}", p.arn.replace(":iotwireless:", ":iot:"));
            self.exists(ctx, "DescribeCertificate", &arn, ("certificateId", id))
                .await?;
        }
        self.call(&p, meta.name, &input).map(OpOutput::json)
    }
}
