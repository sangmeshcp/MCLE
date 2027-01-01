//! Classic Elastic Load Balancing (API version 2012-06-01). Load balancers are records: they
//! carry no traffic and run no health checks.

#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod policies;

use mcle_cloud_aws::{query, xml};
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const BALANCER: &str = "classic_load_balancer";
const MAX_TAGS: usize = 10;

pub struct Elb {
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    // Every operation is custom; the generic facade still checks the declarations.
    let _ = GenericCrudFacade::new(
        host,
        &gen::MANIFEST,
        &gen::ROUTES,
        &gen::OPS,
        &gen::CRUD_RESOURCES,
        adapter
            .crud_shaper(gen::MANIFEST.protocol)
            .unwrap_or_else(|| Arc::new(NoShaper)),
    );
    Arc::new(Elb { host: host.clone() })
}

pub(crate) fn error(code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code(code)
}

pub(crate) fn invalid(msg: impl Into<String>) -> CloudError {
    error("ValidationError", msg)
}

pub(crate) fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

pub(crate) fn list(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

pub(crate) fn strings(v: &Value) -> Vec<String> {
    list(v)
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

pub(crate) fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

pub(crate) fn truthy(v: &Value) -> bool {
    v.as_bool() == Some(true) || v.as_str() == Some("true")
}

pub(crate) fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str, CloudError> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{k} is required")))
}

fn some_of(v: &Value, k: &str) -> Result<Vec<Value>, CloudError> {
    let found = list(&v[k]);
    if found.is_empty() {
        return Err(invalid(format!("{k} is required")));
    }
    Ok(found)
}

fn parent(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, region } => format!("{account}/{region}"),
        _ => "000000000000/us-east-1".into(),
    }
}

fn region(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { region, .. } => region.clone(),
        _ => "us-east-1".into(),
    }
}

/// A listener as a request gives it, checked and with its defaults.
fn listener(l: &Value) -> Result<Value, CloudError> {
    let protocol = text(l, "Protocol").to_ascii_uppercase();
    let secure = matches!(protocol.as_str(), "HTTPS" | "SSL");
    let web = matches!(protocol.as_str(), "HTTP" | "HTTPS");
    if !web && !secure && protocol != "TCP" {
        return Err(error("UnsupportedProtocol", "Unsupported protocol"));
    }
    let instance = match l["InstanceProtocol"].as_str() {
        Some(p) => p.to_ascii_uppercase(),
        None => protocol.clone(),
    };
    let instance_web = matches!(instance.as_str(), "HTTP" | "HTTPS");
    if instance_web != web || !matches!(instance.as_str(), "HTTP" | "HTTPS" | "TCP" | "SSL") {
        return Err(error(
            "InvalidConfigurationRequest",
            "The instance protocol must be of the same layer as the load balancer protocol",
        ));
    }
    let port = |k: &str| {
        number(&l[k])
            .filter(|p| (1..=65535).contains(p))
            .ok_or_else(|| invalid(format!("{k} must be a port")))
    };
    let mut out = json!({
        "Protocol": protocol, "LoadBalancerPort": port("LoadBalancerPort")?,
        "InstanceProtocol": instance, "InstancePort": port("InstancePort")?,
    });
    let certificate = text(l, "SSLCertificateId");
    if secure {
        if !certificate.starts_with("arn:") {
            return Err(error(
                "CertificateNotFound",
                "A secure listener needs the ARN of a certificate",
            ));
        }
        out["SSLCertificateId"] = json!(certificate);
    } else if !certificate.is_empty() {
        return Err(invalid("Only HTTPS and SSL listeners take a certificate"));
    }
    Ok(out)
}

fn described(l: &Value) -> Value {
    let mut listener = l.clone();
    let policies = listener
        .as_object_mut()
        .and_then(|o| o.remove("_policies"))
        .unwrap_or_else(|| json!([]));
    json!({"Listener": listener, "PolicyNames": policies})
}

fn check_tags(tags: &[Value]) -> Result<(), CloudError> {
    let mut keys: Vec<&str> = tags.iter().map(|t| text(t, "Key")).collect();
    if keys
        .iter()
        .any(|k| k.is_empty() || k.len() > 128 || k.starts_with("aws:"))
    {
        return Err(invalid("Invalid tag key"));
    }
    keys.sort_unstable();
    if keys.windows(2).any(|w| w[0] == w[1]) {
        return Err(error("DuplicateTagKeys", "A tag key appears twice"));
    }
    if keys.len() > MAX_TAGS {
        return Err(error(
            "TooManyTags",
            "A load balancer holds at most 10 tags",
        ));
    }
    Ok(())
}

impl Elb {
    fn engine(&self) -> CrudEngine {
        CrudEngine::new(&self.host)
    }

    pub(crate) fn balancers(&self, ctx: &RequestContext) -> Vec<CrudRecord> {
        self.engine().list(&ctx.sandbox, BALANCER, &parent(ctx))
    }

    pub(crate) fn balancer(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.engine()
            .get(&ctx.sandbox, BALANCER, &format!("{}/{name}", parent(ctx)))
            .ok_or_else(|| {
                error(
                    "LoadBalancerNotFound",
                    format!("There is no ACTIVE Load Balancer named '{name}'"),
                )
            })
    }

    /// The load balancer the request names.
    pub(crate) fn named(&self, ctx: &RequestContext, b: &Value) -> Result<CrudRecord, CloudError> {
        self.balancer(ctx, required(b, "LoadBalancerName")?)
    }

    pub(crate) fn save(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<(), CloudError> {
        self.engine().replace(&ctx.sandbox, rec, body).map(|_| ())
    }

    /// A record of EC2 (`subnet`, `security_group`, `instance`).
    fn ec2(&self, ctx: &RequestContext, ty: &str, id: &str) -> Option<Value> {
        self.engine()
            .get(&ctx.sandbox, ty, &format!("{}/{id}", parent(ctx)))
            .map(|r| r.body)
    }

    /// The VPC and zones of `subnets`, which must be of one VPC and of different zones.
    fn placement(
        &self,
        ctx: &RequestContext,
        subnets: &[String],
    ) -> Result<(Value, Vec<Value>), CloudError> {
        let mut vpc = Value::Null;
        let mut zones = Vec::new();
        for id in subnets {
            let subnet = self
                .ec2(ctx, "subnet", id)
                .ok_or_else(|| error("SubnetNotFound", format!("Invalid subnet id: {id}")))?;
            if !vpc.is_null() && vpc != subnet["VpcId"] {
                return Err(error("InvalidSubnet", "The subnets are in different VPCs"));
            }
            vpc = subnet["VpcId"].clone();
            if zones.contains(&subnet["AvailabilityZone"]) {
                return Err(error(
                    "InvalidConfigurationRequest",
                    "A load balancer cannot be attached to multiple subnets in one zone",
                ));
            }
            zones.push(subnet["AvailabilityZone"].clone());
        }
        Ok((vpc, zones))
    }

    fn check_groups(
        &self,
        ctx: &RequestContext,
        groups: &[String],
        vpc: &Value,
    ) -> Result<(), CloudError> {
        for id in groups {
            if !self
                .ec2(ctx, "security_group", id)
                .is_some_and(|g| g["VpcId"] == *vpc)
            {
                return Err(error(
                    "InvalidSecurityGroup",
                    format!("The security group {id} is not in the load balancer's VPC"),
                ));
            }
        }
        Ok(())
    }

    fn create(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = required(b, "LoadBalancerName")?;
        if name.len() > 32
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            || name.starts_with('-')
            || name.ends_with('-')
        {
            return Err(invalid(format!("{name:?} is not a load balancer name")));
        }
        let listeners = some_of(b, "Listeners")?
            .iter()
            .map(listener)
            .collect::<Result<Vec<_>, _>>()?;
        let mut ports: Vec<u64> = listeners
            .iter()
            .filter_map(|l| l["LoadBalancerPort"].as_u64())
            .collect();
        ports.sort_unstable();
        if ports.windows(2).any(|w| w[0] == w[1]) {
            return Err(error("DuplicateListener", "Two listeners use one port"));
        }
        let scheme = b["Scheme"].as_str().unwrap_or("internet-facing");
        if !matches!(scheme, "internet-facing" | "internal") {
            return Err(error("InvalidScheme", "Invalid scheme"));
        }
        let subnets = strings(&b["Subnets"]);
        let mut zones: Vec<Value> = list(&b["AvailabilityZones"]);
        let groups = strings(&b["SecurityGroups"]);
        let vpc = if subnets.is_empty() {
            if zones.is_empty() {
                return Err(invalid("Give AvailabilityZones or Subnets"));
            }
            if scheme == "internal" || !groups.is_empty() {
                return Err(error(
                    "InvalidConfigurationRequest",
                    "Schemes and security groups apply to load balancers in a VPC",
                ));
            }
            let region = region(ctx);
            if let Some(z) = zones
                .iter()
                .find(|z| !z.as_str().is_some_and(|z| z.starts_with(&region)))
            {
                return Err(invalid(format!("{z} is not a zone of {region}")));
            }
            Value::Null
        } else {
            if !zones.is_empty() {
                return Err(invalid("Give AvailabilityZones or Subnets, not both"));
            }
            let (vpc, found) = self.placement(ctx, &subnets)?;
            zones = found;
            self.check_groups(ctx, &groups, &vpc)?;
            vpc
        };
        let tags = list(&b["Tags"]);
        check_tags(&tags)?;
        let id = format!("{}/{name}", parent(ctx));
        let request = json!({
            "Listeners": listeners, "Scheme": scheme, "Subnets": subnets,
            "AvailabilityZones": list(&b["AvailabilityZones"]), "SecurityGroups": groups,
        });
        if let Some(existing) = self.engine().get(&ctx.sandbox, BALANCER, &id) {
            // The same request again succeeds.
            if existing.body["_request"] == request {
                return Ok(json!({"DNSName": existing.body["DNSName"]}));
            }
            return Err(error(
                "DuplicateLoadBalancerName",
                format!("A load balancer named {name} exists with another configuration"),
            ));
        }
        let region = region(ctx);
        let random = self.host.ids.alnum(10).to_ascii_lowercase();
        let internal = if scheme == "internal" {
            "internal-"
        } else {
            ""
        };
        let dns = format!("{internal}{name}-{random}.{region}.elb.amazonaws.com");
        let check = format!("TCP:{}", listeners[0]["InstancePort"]);
        let created = self.host.clock.now().format(&Rfc3339).unwrap_or_default();
        let mut body = json!({
            "LoadBalancerName": name, "DNSName": dns, "CreatedTime": created,
            "CanonicalHostedZoneName": dns, "CanonicalHostedZoneNameID": "Z35SXDOTRQ7X7K",
            "Scheme": scheme, "AvailabilityZones": zones, "Subnets": subnets,
            "SecurityGroups": groups, "Instances": [], "BackendServerDescriptions": [],
            "HealthCheck": {"Target": check, "Interval": 30, "Timeout": 5,
                "UnhealthyThreshold": 2, "HealthyThreshold": 10},
            "_listeners": listeners, "_tags": tags, "_policies": [], "_request": request,
        });
        if !vpc.is_null() {
            body["VPCId"] = vpc;
        }
        let target = CrudTarget {
            id,
            name: name.to_string(),
            parent: parent(ctx),
        };
        self.engine()
            .create(&ctx.sandbox, BALANCER, &target, body)?;
        Ok(json!({ "DNSName": dns }))
    }

    fn describe(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let names = strings(&b["LoadBalancerNames"]);
        let found = if names.is_empty() {
            self.balancers(ctx)
        } else {
            names
                .iter()
                .map(|n| self.balancer(ctx, n))
                .collect::<Result<_, _>>()?
        };
        let size = match &b["PageSize"] {
            Value::Null => 400,
            v => number(v)
                .filter(|n| (1..=400).contains(n))
                .ok_or_else(|| invalid("PageSize must be between 1 and 400"))?,
        } as usize;
        let start: usize = match b["Marker"].as_str() {
            Some(m) => m.parse().map_err(|_| invalid("Invalid Marker"))?,
            None => 0,
        };
        let total = found.len();
        let shown: Vec<Value> = found
            .into_iter()
            .skip(start)
            .take(size)
            .map(|r| {
                let mut v = r.body.clone();
                let listeners: Vec<Value> = list(&v["_listeners"]).iter().map(described).collect();
                let policies = policies::summary(&v);
                if let Some(o) = v.as_object_mut() {
                    o.retain(|k, _| !k.starts_with('_'));
                }
                v["ListenerDescriptions"] = json!(listeners);
                v["Policies"] = policies;
                v["SourceSecurityGroup"] =
                    json!({"OwnerAlias": "amazon-elb", "GroupName": "amazon-elb-sg"});
                v
            })
            .collect();
        let mut out = json!({ "LoadBalancerDescriptions": shown });
        if start + size < total {
            out["NextMarker"] = json!((start + size).to_string());
        }
        Ok(out)
    }

    fn add_listeners(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.named(ctx, b)?;
        let mut body = rec.body.clone();
        let mut held = list(&body["_listeners"]);
        for given in some_of(b, "Listeners")? {
            let new = listener(&given)?;
            match held
                .iter()
                .find(|l| l["LoadBalancerPort"] == new["LoadBalancerPort"])
            {
                Some(old) => {
                    let mut old = old.clone();
                    if let Some(o) = old.as_object_mut() {
                        o.remove("_policies");
                    }
                    if old != new {
                        return Err(error(
                            "DuplicateListener",
                            "A listener with other settings uses the port",
                        ));
                    }
                }
                None => held.push(new),
            }
        }
        body["_listeners"] = json!(held);
        self.save(ctx, rec, body)?;
        Ok(json!({}))
    }

    fn health_check(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.named(ctx, b)?;
        let check = &b["HealthCheck"];
        let target = required(check, "Target")?;
        let (protocol, rest) = target.split_once(':').unwrap_or((target, ""));
        let (port, path) = match rest.find('/') {
            Some(at) => (&rest[..at], &rest[at..]),
            None => (rest, ""),
        };
        let path_fits = match protocol {
            "HTTP" | "HTTPS" => !path.is_empty(),
            "TCP" | "SSL" => path.is_empty(),
            _ => false,
        };
        if !path_fits || port.parse::<u16>().map_or(true, |p| p == 0) {
            return Err(invalid(format!("{target:?} is not a health check target")));
        }
        let bounded = |k: &str, min: u64, max: u64| {
            number(&check[k])
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| invalid(format!("{k} must be between {min} and {max}")))
        };
        let (interval, timeout) = (bounded("Interval", 5, 300)?, bounded("Timeout", 2, 60)?);
        if timeout >= interval {
            return Err(invalid("Timeout must be less than Interval"));
        }
        let value = json!({
            "Target": target, "Interval": interval, "Timeout": timeout,
            "UnhealthyThreshold": bounded("UnhealthyThreshold", 2, 10)?,
            "HealthyThreshold": bounded("HealthyThreshold", 2, 10)?,
        });
        let mut body = rec.body.clone();
        body["HealthCheck"] = value.clone();
        self.save(ctx, rec, body)?;
        Ok(json!({ "HealthCheck": value }))
    }

    /// `RegisterInstancesWithLoadBalancer` and `DeregisterInstancesFromLoadBalancer`.
    fn instances(
        &self,
        ctx: &RequestContext,
        register: bool,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let rec = self.named(ctx, b)?;
        let mut body = rec.body.clone();
        let mut held = list(&body["Instances"]);
        for given in some_of(b, "Instances")? {
            let id = required(&given, "InstanceId")?;
            let present = held.iter().any(|i| i["InstanceId"] == id);
            if register {
                if self.ec2(ctx, "instance", id).is_none() {
                    return Err(error("InvalidInstance", format!("Invalid instance: {id}")));
                }
                if !present {
                    held.push(json!({ "InstanceId": id }));
                }
            } else {
                if !present {
                    return Err(error("InvalidInstance", format!("{id} is not registered")));
                }
                held.retain(|i| i["InstanceId"] != id);
            }
        }
        body["Instances"] = json!(held);
        self.save(ctx, rec, body)?;
        Ok(json!({ "Instances": held }))
    }

    fn instance_health(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.named(ctx, b)?;
        let registered = list(&rec.body["Instances"]);
        let mut wanted = list(&b["Instances"]);
        if wanted.is_empty() {
            wanted = registered.clone();
        }
        let states = wanted
            .iter()
            .map(|w| {
                let id = text(w, "InstanceId");
                if !registered.iter().any(|i| i["InstanceId"] == id) {
                    return Err(error("InvalidInstance", format!("{id} is not registered")));
                }
                let running = self
                    .ec2(ctx, "instance", id)
                    .is_some_and(|i| i["State"]["Name"] == "running");
                Ok(if running {
                    json!({"InstanceId": id, "State": "InService", "ReasonCode": "N/A", "Description": "N/A"})
                } else {
                    json!({"InstanceId": id, "State": "OutOfService", "ReasonCode": "Instance",
                        "Description": "Instance is not running."})
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(json!({ "InstanceStates": states }))
    }

    /// Subnets, zones and security groups of a load balancer.
    fn network(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let rec = self.named(ctx, b)?;
        let mut body = rec.body.clone();
        let in_vpc = !body["VPCId"].is_null();
        let wants_vpc = !op.ends_with("AvailabilityZonesForLoadBalancer");
        if in_vpc != wants_vpc {
            return Err(error(
                "InvalidConfigurationRequest",
                if in_vpc {
                    "Change the subnets of a load balancer in a VPC"
                } else {
                    "The load balancer is not in a VPC"
                },
            ));
        }
        let (member, out) = match op {
            "ApplySecurityGroupsToLoadBalancer" => {
                let groups = strings(&b["SecurityGroups"]);
                if groups.is_empty() {
                    return Err(invalid("SecurityGroups is required"));
                }
                self.check_groups(ctx, &groups, &body["VPCId"])?;
                ("SecurityGroups", json!(groups))
            }
            "AttachLoadBalancerToSubnets" | "DetachLoadBalancerFromSubnets" => {
                let given = strings(&b["Subnets"]);
                if given.is_empty() {
                    return Err(invalid("Subnets is required"));
                }
                let mut held = strings(&body["Subnets"]);
                if op == "AttachLoadBalancerToSubnets" {
                    for s in given {
                        if !held.contains(&s) {
                            held.push(s);
                        }
                    }
                } else {
                    held.retain(|s| !given.contains(s));
                }
                if held.is_empty() {
                    return Err(error(
                        "InvalidConfigurationRequest",
                        "A load balancer keeps at least one subnet",
                    ));
                }
                let (vpc, zones) = self.placement(ctx, &held)?;
                if vpc != body["VPCId"] {
                    return Err(error("InvalidSubnet", "The subnet is in another VPC"));
                }
                body["AvailabilityZones"] = json!(zones);
                ("Subnets", json!(held))
            }
            _ => {
                let given = some_of(b, "AvailabilityZones")?;
                let mut held = list(&body["AvailabilityZones"]);
                if op == "EnableAvailabilityZonesForLoadBalancer" {
                    let region = region(ctx);
                    for z in given {
                        if !z.as_str().is_some_and(|z| z.starts_with(&region)) {
                            return Err(invalid(format!("{z} is not a zone of {region}")));
                        }
                        if !held.contains(&z) {
                            held.push(z);
                        }
                    }
                } else {
                    held.retain(|z| !given.contains(z));
                }
                if held.is_empty() {
                    return Err(error(
                        "InvalidConfigurationRequest",
                        "A load balancer keeps at least one zone",
                    ));
                }
                ("AvailabilityZones", json!(held))
            }
        };
        body[member] = out.clone();
        self.save(ctx, rec, body)?;
        Ok(json!({ member: out }))
    }

    fn tags(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let names = strings(&b["LoadBalancerNames"]);
        if names.is_empty() || names.len() > 20 {
            return Err(invalid("LoadBalancerNames takes 1 to 20 names"));
        }
        let records = names
            .iter()
            .map(|n| self.balancer(ctx, n))
            .collect::<Result<Vec<_>, _>>()?;
        if op == "DescribeTags" {
            let out: Vec<Value> = records
                .iter()
                .map(|r| json!({"LoadBalancerName": r.name, "Tags": r.body["_tags"]}))
                .collect();
            return Ok(json!({ "TagDescriptions": out }));
        }
        let given = some_of(b, "Tags")?;
        if op == "AddTags" {
            check_tags(&given)?;
        }
        let mut changed = Vec::new();
        for rec in records {
            let mut tags = list(&rec.body["_tags"]);
            tags.retain(|t| !given.iter().any(|g| g["Key"] == t["Key"]));
            if op == "AddTags" {
                tags.extend(given.clone());
                check_tags(&tags)?;
            }
            let mut body = rec.body.clone();
            body["_tags"] = json!(tags);
            changed.push((rec, body));
        }
        for (rec, body) in changed {
            self.save(ctx, rec, body)?;
        }
        Ok(json!({}))
    }

    fn run(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        Ok(match op {
            "CreateLoadBalancer" => self.create(ctx, b)?,
            "DescribeLoadBalancers" => self.describe(ctx, b)?,
            "DeleteLoadBalancer" => {
                // Deleting one that does not exist succeeds.
                if let Ok(rec) = self.named(ctx, b) {
                    self.engine().delete(&ctx.sandbox, BALANCER, &rec.id);
                }
                json!({})
            }
            "CreateLoadBalancerListeners" => self.add_listeners(ctx, b)?,
            "DeleteLoadBalancerListeners" => {
                let rec = self.named(ctx, b)?;
                let ports: Vec<u64> = some_of(b, "LoadBalancerPorts")?
                    .iter()
                    .filter_map(number)
                    .collect();
                let mut body = rec.body.clone();
                let mut held = list(&body["_listeners"]);
                held.retain(|l| {
                    !l["LoadBalancerPort"]
                        .as_u64()
                        .is_some_and(|p| ports.contains(&p))
                });
                body["_listeners"] = json!(held);
                self.save(ctx, rec, body)?;
                json!({})
            }
            "SetLoadBalancerListenerSSLCertificate" => {
                let rec = self.named(ctx, b)?;
                let certificate = required(b, "SSLCertificateId")?;
                if !certificate.starts_with("arn:") {
                    return Err(error("CertificateNotFound", "Give a certificate ARN"));
                }
                let mut body = rec.body.clone();
                let found = body["_listeners"]
                    .as_array_mut()
                    .into_iter()
                    .flatten()
                    .find(|l| l["LoadBalancerPort"].as_u64() == number(&b["LoadBalancerPort"]))
                    .ok_or_else(|| error("ListenerNotFound", "No listener uses the port"))?;
                if found["SSLCertificateId"].is_null() {
                    return Err(error(
                        "InvalidConfigurationRequest",
                        "Only HTTPS and SSL listeners take a certificate",
                    ));
                }
                found["SSLCertificateId"] = json!(certificate);
                self.save(ctx, rec, body)?;
                json!({})
            }
            "ConfigureHealthCheck" => self.health_check(ctx, b)?,
            "RegisterInstancesWithLoadBalancer" => self.instances(ctx, true, b)?,
            "DeregisterInstancesFromLoadBalancer" => self.instances(ctx, false, b)?,
            "DescribeInstanceHealth" => self.instance_health(ctx, b)?,
            "ApplySecurityGroupsToLoadBalancer"
            | "AttachLoadBalancerToSubnets"
            | "DetachLoadBalancerFromSubnets"
            | "EnableAvailabilityZonesForLoadBalancer"
            | "DisableAvailabilityZonesForLoadBalancer" => self.network(ctx, op, b)?,
            "AddTags" | "RemoveTags" | "DescribeTags" => self.tags(ctx, op, b)?,
            "DescribeAccountLimits" => json!({"Limits": [
                {"Name": "classic-load-balancers", "Max": "20"},
                {"Name": "classic-listeners", "Max": "100"},
                {"Name": "classic-registered-instances", "Max": "1000"},
            ]}),
            _ => self.policy_op(ctx, op, b)?,
        })
    }

    fn render(ctx: &RequestContext, value: &Value) -> OpOutput {
        let res = gen::CRUD_RESOURCES.first();
        let hint = |k: &str| res.and_then(|r| r.hint(k));
        let style = xml::Style {
            default_item: "member",
            hint: &hint,
            rename: xml::same,
            wire: false,
        };
        query::render_with(
            &ctx.op,
            hint("xml.ns").unwrap_or(""),
            &ctx.request_id,
            value,
            &style,
        )
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Elb {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Self::render(ctx, &self.run(ctx, meta.name, &input.body)?))
    }
}
