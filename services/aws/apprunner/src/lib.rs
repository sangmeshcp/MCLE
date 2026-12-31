#![forbid(unsafe_code)]
//! The control plane of AWS App Runner. No container or build runs. A call that starts an
//! operation answers `OPERATION_IN_PROGRESS`, and the operation finishes when the service is
//! next read, so waiters work whatever the clock does.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const SERVICE: &str = "service";
const CONNECTION: &str = "connection";
const SCALING: &str = "autoscalingconfiguration";
const CONNECTOR: &str = "vpcconnector";
const DEFAULT_SCALING: &str = "DefaultConfiguration";
const DEFAULT_SCALING_ID: &str = "00000000000000000000000000000001";
const PAGE: usize = 20;
const MAX_TAGS: usize = 50;
/// Scaling configurations report their status in lower case, which the Terraform provider
/// waits for, though the API model spells it in capitals.
const ACTIVE: &str = "active";
const INACTIVE: &str = "inactive";

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

fn missing(arn: &str) -> CloudError {
    CloudError::invalid(format!("Resource {arn} was not found."))
        .with_code("ResourceNotFoundException")
}

fn state_error(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidStateException")
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn check_name(name: &str, max: usize) -> Result<(), CloudError> {
    let ok = (4..=max).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
    ok.then_some(()).ok_or_else(|| {
        invalid(format!(
            "{name:?} must be 4 to {max} letters, digits, hyphens or underscores."
        ))
    })
}

/// A record without the members MCLE keeps for itself.
fn public(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    v
}

fn pick(v: &Value, members: &[&str]) -> Value {
    Value::Object(
        members
            .iter()
            .filter_map(|m| Some((m.to_string(), v.get(*m)?.clone())))
            .collect::<Map<_, _>>(),
    )
}

/// Sent members over the defaults.
fn merged(defaults: Value, sent: &Value) -> Value {
    let mut out = defaults;
    if let (Some(o), Some(s)) = (out.as_object_mut(), sent.as_object()) {
        for (k, v) in s {
            if !v.is_null() {
                o.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

fn tags_of(list: &Value, into: &mut BTreeMap<String, String>) -> Result<(), CloudError> {
    for t in list.as_array().into_iter().flatten() {
        let key = text(t, "Key");
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") {
            return Err(invalid(
                "A tag key is 1 to 128 characters and not aws: prefixed.",
            ));
        }
        into.insert(key.into(), text(t, "Value").into());
    }
    if into.len() > MAX_TAGS {
        return Err(invalid(format!("A resource can have {MAX_TAGS} tags.")));
    }
    Ok(())
}

fn page(body: &Value, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let start = match body["NextToken"].as_str() {
        None | Some("") => 0,
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid("NextToken is not valid."))?,
    };
    let size = body["MaxResults"]
        .as_u64()
        .map_or(PAGE, |n| (n as usize).clamp(1, 100));
    let end = items.len().min(start.saturating_add(size));
    let mut out = json!({ member: items.get(start..end).unwrap_or_default() });
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    Ok(out)
}

struct AppRunner {
    host: Host,
    records: Store<Value>,
    changes: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(AppRunner {
        host: host.clone(),
        records: Store::new(host.state.clone(), "apprunner"),
        changes: Mutex::new(()),
    })
}

impl AppRunner {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn arn(ctx: &RequestContext, rest: &str) -> String {
        let (account, region) = location(ctx);
        format!("arn:aws:apprunner:{region}:{account}:{rest}")
    }

    fn key(ctx: &RequestContext, kind: &str, arn: &str) -> String {
        let (a, r) = location(ctx);
        format!("{a}/{r}/{kind}/{arn}")
    }

    fn put(
        &self,
        ctx: &RequestContext,
        kind: &str,
        arn: &str,
        v: &Value,
    ) -> Result<(), CloudError> {
        self.records
            .put(&ctx.sandbox, &Self::key(ctx, kind, arn), v)?;
        Ok(())
    }

    fn all(&self, ctx: &RequestContext, kind: &str) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .records
            .list(&ctx.sandbox, &Self::key(ctx, kind, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        if kind == SCALING {
            let default = Self::arn(
                ctx,
                &format!("{SCALING}/{DEFAULT_SCALING}/1/{DEFAULT_SCALING_ID}"),
            );
            if !out
                .iter()
                .any(|c| c["AutoScalingConfigurationArn"] == default.as_str())
            {
                let chosen = out.iter().any(|c| c["IsDefault"] == true);
                out.push(json!({
                    "AutoScalingConfigurationArn": default,
                    "AutoScalingConfigurationName": DEFAULT_SCALING,
                    "AutoScalingConfigurationRevision": 1, "Status": ACTIVE,
                    "MaxConcurrency": 100, "MinSize": 1, "MaxSize": 25,
                    "CreatedAt": 0, "IsDefault": !chosen,
                }));
            }
        }
        out.sort_by_key(|v| v["CreatedAt"].as_f64().map(|t| t as i64));
        out
    }

    fn get(
        &self,
        ctx: &RequestContext,
        kind: &str,
        member: &str,
        arn: &str,
    ) -> Result<Value, CloudError> {
        self.all(ctx, kind)
            .into_iter()
            .find(|v| v[member] == arn)
            .ok_or_else(|| missing(arn))
    }

    fn service(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        self.get(ctx, SERVICE, "ServiceArn", text(body, "ServiceArn"))
    }

    /// Finishes a service's pending operation.
    fn settle(&self, ctx: &RequestContext, mut service: Value) -> Result<Value, CloudError> {
        let Some(target) = service["_settles_to"].as_str().map(str::to_string) else {
            return Ok(service);
        };
        let now = self.now();
        service["Status"] = json!(target);
        service["UpdatedAt"] = json!(now);
        if target == "DELETED" {
            service["DeletedAt"] = json!(now);
        }
        if let Some(o) = service.as_object_mut() {
            o.remove("_settles_to");
        }
        for op in service["_operations"].as_array_mut().into_iter().flatten() {
            if op["Status"] == "IN_PROGRESS" {
                op["Status"] = json!("SUCCEEDED");
                op["EndedAt"] = json!(now);
                op["UpdatedAt"] = json!(now);
            }
        }
        let arn = text(&service, "ServiceArn").to_string();
        self.put(ctx, SERVICE, &arn, &service)?;
        Ok(service)
    }

    /// Records an operation that will leave the service `settles_to`.
    fn start(
        &self,
        ctx: &RequestContext,
        mut service: Value,
        kind: &str,
        settles_to: &str,
    ) -> Result<Value, CloudError> {
        let now = self.now();
        let id = self.host.ids.uuid().to_string();
        let arn = text(&service, "ServiceArn").to_string();
        service["Status"] = json!("OPERATION_IN_PROGRESS");
        service["UpdatedAt"] = json!(now);
        service["_settles_to"] = json!(settles_to);
        if let Some(ops) = service["_operations"].as_array_mut() {
            ops.insert(
                0,
                json!({"Id": id, "Type": kind, "Status": "IN_PROGRESS", "TargetArn": arn,
                       "StartedAt": now, "UpdatedAt": now}),
            );
        }
        self.put(ctx, SERVICE, &arn, &service)?;
        Ok(json!({"Service": public(&service), "OperationId": id}))
    }

    fn require(service: &Value, states: &[&str]) -> Result<(), CloudError> {
        let status = text(service, "Status");
        if states.contains(&status) {
            Ok(())
        } else {
            Err(state_error(format!(
                "The service is {status}; this needs {}.",
                states.join(" or ")
            )))
        }
    }

    fn source(&self, ctx: &RequestContext, source: &Value) -> Result<Value, CloudError> {
        let image = &source["ImageRepository"];
        let code = &source["CodeRepository"];
        let auth = &source["AuthenticationConfiguration"];
        let mut out = source.clone();
        let auto =
            match (image.is_object(), code.is_object()) {
                (true, false) => {
                    if text(image, "ImageIdentifier").is_empty() {
                        return Err(invalid("ImageIdentifier is required."));
                    }
                    match text(image, "ImageRepositoryType") {
                        "ECR" if text(auth, "AccessRoleArn").is_empty() => {
                            return Err(invalid("A private ECR image needs an AccessRoleArn."))
                        }
                        "ECR" => true,
                        "ECR_PUBLIC" if source["AutoDeploymentsEnabled"] == true => {
                            return Err(invalid(
                                "ECR_PUBLIC does not support automatic deployments.",
                            ))
                        }
                        "ECR_PUBLIC" => false,
                        _ => return Err(invalid("ImageRepositoryType must be ECR or ECR_PUBLIC.")),
                    }
                }
                (false, true) => {
                    let arn = text(auth, "ConnectionArn");
                    let connection = self.get(ctx, CONNECTION, "ConnectionArn", arn)?;
                    if connection["Status"] != "AVAILABLE" {
                        return Err(invalid("The connection is not available."));
                    }
                    true
                }
                _ => return Err(invalid(
                    "SourceConfiguration needs exactly one of ImageRepository and CodeRepository.",
                )),
            };
        if out["AutoDeploymentsEnabled"].is_null() {
            out["AutoDeploymentsEnabled"] = json!(auto);
        }
        Ok(out)
    }

    fn network(&self, ctx: &RequestContext, sent: &Value) -> Result<Value, CloudError> {
        let network = merged(
            json!({"EgressConfiguration": {"EgressType": "DEFAULT"},
                   "IngressConfiguration": {"IsPubliclyAccessible": true},
                   "IpAddressType": "IPV4"}),
            sent,
        );
        if network["EgressConfiguration"]["EgressType"] == "VPC" {
            let arn = text(&network["EgressConfiguration"], "VpcConnectorArn");
            let c = self.get(ctx, CONNECTOR, "VpcConnectorArn", arn)?;
            if c["Status"] != "ACTIVE" {
                return Err(invalid("The VPC connector is not active."));
            }
        }
        Ok(network)
    }

    /// The summary of the scaling configuration a service names, or of the default one.
    fn scaling_summary(
        &self,
        ctx: &RequestContext,
        arn: Option<&str>,
    ) -> Result<Value, CloudError> {
        let all = self.all(ctx, SCALING);
        let found = match arn {
            Some(a) => all
                .iter()
                .find(|c| c["AutoScalingConfigurationArn"] == a && c["Status"] == ACTIVE),
            None => all.iter().find(|c| c["IsDefault"] == true),
        };
        let c = found.ok_or_else(|| missing(arn.unwrap_or("default configuration")))?;
        Ok(pick(
            c,
            &[
                "AutoScalingConfigurationArn",
                "AutoScalingConfigurationName",
                "AutoScalingConfigurationRevision",
            ],
        ))
    }

    fn check_observability(v: &Value) -> Result<(), CloudError> {
        if v["ObservabilityEnabled"] == true {
            return Err(invalid(
                "MCLE does not implement observability configurations.",
            ));
        }
        Ok(())
    }

    fn health(sent: &Value) -> Value {
        merged(
            json!({"Protocol": "TCP", "Path": "/", "Interval": 5, "Timeout": 2,
                   "HealthyThreshold": 1, "UnhealthyThreshold": 5}),
            sent,
        )
    }

    fn create_service(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "ServiceName");
        check_name(name, 40)?;
        if self
            .all(ctx, SERVICE)
            .iter()
            .any(|s| s["ServiceName"] == name && s["Status"] != "DELETED")
        {
            return Err(invalid(format!(
                "Service with the name {name} already exists."
            )));
        }
        Self::check_observability(&body["ObservabilityConfiguration"])?;
        let id = self.host.ids.hex(32);
        let (_, region) = location(ctx);
        let arn = Self::arn(ctx, &format!("{SERVICE}/{name}/{id}"));
        let mut tags = BTreeMap::new();
        tags_of(&body["Tags"], &mut tags)?;
        let now = self.now();
        let mut service = json!({
            "ServiceName": name, "ServiceId": id, "ServiceArn": arn,
            "ServiceUrl": format!("{}.{region}.awsapprunner.com", self.host.ids.hex(10)),
            "CreatedAt": now,
            "SourceConfiguration": self.source(ctx, &body["SourceConfiguration"])?,
            "InstanceConfiguration": merged(json!({"Cpu": "1024", "Memory": "2048"}),
                                            &body["InstanceConfiguration"]),
            "HealthCheckConfiguration": Self::health(&body["HealthCheckConfiguration"]),
            "NetworkConfiguration": self.network(ctx, &body["NetworkConfiguration"])?,
            "AutoScalingConfigurationSummary":
                self.scaling_summary(ctx, body["AutoScalingConfigurationArn"].as_str())?,
            "_operations": [], "_tags": tags,
        });
        for k in ["EncryptionConfiguration", "ObservabilityConfiguration"] {
            if body[k].is_object() {
                service[k] = body[k].clone();
            }
        }
        self.start(ctx, service, "CREATE_SERVICE", "RUNNING")
    }

    fn update_service(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let mut service = self.service(ctx, body)?;
        Self::require(&service, &["RUNNING"])?;
        Self::check_observability(&body["ObservabilityConfiguration"])?;
        if body["SourceConfiguration"].is_object() {
            let source = merged(
                service["SourceConfiguration"].clone(),
                &body["SourceConfiguration"],
            );
            let mut source = source;
            // A new repository of the other kind replaces the old one.
            for (new, old) in [
                ("ImageRepository", "CodeRepository"),
                ("CodeRepository", "ImageRepository"),
            ] {
                if body["SourceConfiguration"][new].is_object() {
                    if let Some(o) = source.as_object_mut() {
                        o.remove(old);
                    }
                }
            }
            service["SourceConfiguration"] = self.source(ctx, &source)?;
        }
        for k in ["InstanceConfiguration", "HealthCheckConfiguration"] {
            if body[k].is_object() {
                service[k] = merged(service[k].clone(), &body[k]);
            }
        }
        if body["NetworkConfiguration"].is_object() {
            let network = merged(
                service["NetworkConfiguration"].clone(),
                &body["NetworkConfiguration"],
            );
            service["NetworkConfiguration"] = self.network(ctx, &network)?;
        }
        if let Some(arn) = body["AutoScalingConfigurationArn"].as_str() {
            service["AutoScalingConfigurationSummary"] = self.scaling_summary(ctx, Some(arn))?;
        }
        self.start(ctx, service, "UPDATE_SERVICE", "RUNNING")
    }

    fn live_services(&self, ctx: &RequestContext) -> Result<Vec<Value>, CloudError> {
        let mut out = Vec::new();
        for s in self.all(ctx, SERVICE) {
            let s = self.settle(ctx, s)?;
            if s["Status"] != "DELETED" {
                out.push(s);
            }
        }
        Ok(out)
    }

    fn create_connection(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "ConnectionName");
        check_name(name, 32)?;
        let provider = text(body, "ProviderType");
        if !matches!(provider, "GITHUB" | "BITBUCKET") {
            return Err(invalid("ProviderType must be GITHUB or BITBUCKET."));
        }
        if self
            .all(ctx, CONNECTION)
            .iter()
            .any(|c| c["ConnectionName"] == name)
        {
            return Err(invalid(format!("Connection {name} already exists.")));
        }
        let arn = Self::arn(
            ctx,
            &format!("{CONNECTION}/{name}/{}", self.host.ids.hex(32)),
        );
        let mut tags = BTreeMap::new();
        tags_of(&body["Tags"], &mut tags)?;
        let mut connection = json!({
            "ConnectionName": name, "ConnectionArn": arn, "ProviderType": provider,
            "Status": "AVAILABLE", "CreatedAt": self.now(), "_tags": tags,
        });
        self.put(ctx, CONNECTION, &arn, &connection)?;
        // There is no console to complete the handshake in: later reads find it done.
        connection["Status"] = json!("PENDING_HANDSHAKE");
        Ok(json!({ "Connection": public(&connection) }))
    }

    fn create_scaling(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "AutoScalingConfigurationName");
        check_name(name, 32)?;
        let number = |k: &str, default: i64, max: i64| match body[k].as_i64() {
            None => Ok(default),
            Some(n) if (1..=max).contains(&n) => Ok(n),
            Some(_) => Err(invalid(format!("{k} must be between 1 and {max}."))),
        };
        let concurrency = number("MaxConcurrency", 100, 200)?;
        let (min, max) = (number("MinSize", 1, 25)?, number("MaxSize", 25, 25)?);
        if min > max {
            return Err(invalid("MinSize cannot exceed MaxSize."));
        }
        let revisions = self
            .all(ctx, SCALING)
            .iter()
            .filter(|c| c["AutoScalingConfigurationName"] == name)
            .filter_map(|c| c["AutoScalingConfigurationRevision"].as_u64())
            .max()
            .unwrap_or(0);
        let revision = revisions + 1;
        let arn = Self::arn(
            ctx,
            &format!("{SCALING}/{name}/{revision}/{}", self.host.ids.hex(32)),
        );
        let mut tags = BTreeMap::new();
        tags_of(&body["Tags"], &mut tags)?;
        let config = json!({
            "AutoScalingConfigurationArn": arn, "AutoScalingConfigurationName": name,
            "AutoScalingConfigurationRevision": revision, "Status": ACTIVE,
            "MaxConcurrency": concurrency, "MinSize": min, "MaxSize": max,
            "CreatedAt": self.now(), "IsDefault": false, "_tags": tags,
        });
        self.put(ctx, SCALING, &arn, &config)?;
        Ok(json!({ "AutoScalingConfiguration": self.scaling_out(ctx, &config)? }))
    }

    fn services_using(&self, ctx: &RequestContext, arn: &str) -> Vec<Value> {
        self.all(ctx, SERVICE)
            .into_iter()
            .filter(|s| {
                s["Status"] != "DELETED"
                    && s["_settles_to"] != "DELETED"
                    && s["AutoScalingConfigurationSummary"]["AutoScalingConfigurationArn"] == arn
            })
            .map(|s| s["ServiceArn"].clone())
            .collect()
    }

    fn scaling_out(&self, ctx: &RequestContext, config: &Value) -> Result<Value, CloudError> {
        let name = &config["AutoScalingConfigurationName"];
        let latest = self
            .all(ctx, SCALING)
            .iter()
            .filter(|c| &c["AutoScalingConfigurationName"] == name && c["Status"] == ACTIVE)
            .filter_map(|c| c["AutoScalingConfigurationRevision"].as_u64())
            .max();
        let mut out = public(config);
        out["Latest"] = json!(config["AutoScalingConfigurationRevision"].as_u64() == latest);
        out["HasAssociatedService"] = json!(!self
            .services_using(ctx, text(config, "AutoScalingConfigurationArn"))
            .is_empty());
        Ok(out)
    }

    fn delete_scaling(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let arn = text(body, "AutoScalingConfigurationArn");
        let config = self.get(ctx, SCALING, "AutoScalingConfigurationArn", arn)?;
        let name = &config["AutoScalingConfigurationName"];
        if name == DEFAULT_SCALING || config["Status"] != ACTIVE {
            return Err(invalid("This configuration cannot be deleted."));
        }
        let doomed: Vec<Value> = self
            .all(ctx, SCALING)
            .into_iter()
            .filter(|c| {
                c["Status"] == ACTIVE
                    && if body["DeleteAllRevisions"] == true {
                        &c["AutoScalingConfigurationName"] == name
                    } else {
                        c["AutoScalingConfigurationArn"] == arn
                    }
            })
            .collect();
        for c in &doomed {
            let a = text(c, "AutoScalingConfigurationArn");
            if c["IsDefault"] == true || !self.services_using(ctx, a).is_empty() {
                return Err(invalid(
                    "The configuration is the default or a service uses it.",
                ));
            }
        }
        let now = self.now();
        let mut deleted = Value::Null;
        for mut c in doomed {
            c["Status"] = json!(INACTIVE);
            c["DeletedAt"] = json!(now);
            let a = text(&c, "AutoScalingConfigurationArn").to_string();
            self.put(ctx, SCALING, &a, &c)?;
            if a == arn {
                deleted = c;
            }
        }
        Ok(json!({ "AutoScalingConfiguration": self.scaling_out(ctx, &deleted)? }))
    }

    fn set_default(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let arn = text(body, "AutoScalingConfigurationArn");
        let chosen = self.get(ctx, SCALING, "AutoScalingConfigurationArn", arn)?;
        if chosen["Status"] != ACTIVE {
            return Err(invalid("The configuration is inactive."));
        }
        for mut c in self.all(ctx, SCALING) {
            let a = text(&c, "AutoScalingConfigurationArn").to_string();
            let is = a == arn;
            if c["IsDefault"] != is {
                c["IsDefault"] = json!(is);
                self.put(ctx, SCALING, &a, &c)?;
            }
        }
        let chosen = self.get(ctx, SCALING, "AutoScalingConfigurationArn", arn)?;
        Ok(json!({ "AutoScalingConfiguration": self.scaling_out(ctx, &chosen)? }))
    }

    fn create_connector(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "VpcConnectorName");
        check_name(name, 40)?;
        if !body["Subnets"].as_array().is_some_and(|s| !s.is_empty()) {
            return Err(invalid("Subnets is required."));
        }
        let same: Vec<Value> = self
            .all(ctx, CONNECTOR)
            .into_iter()
            .filter(|c| c["VpcConnectorName"] == name)
            .collect();
        let revision = same.len() + 1;
        let arn = Self::arn(
            ctx,
            &format!("{CONNECTOR}/{name}/{revision}/{}", self.host.ids.hex(32)),
        );
        let mut tags = BTreeMap::new();
        tags_of(&body["Tags"], &mut tags)?;
        let connector = json!({
            "VpcConnectorName": name, "VpcConnectorArn": arn, "VpcConnectorRevision": revision,
            "Subnets": body["Subnets"], "SecurityGroups": body["SecurityGroups"].as_array().cloned().unwrap_or_default(),
            "Status": "ACTIVE", "CreatedAt": self.now(), "_tags": tags,
        });
        self.put(ctx, CONNECTOR, &arn, &connector)?;
        Ok(json!({ "VpcConnector": public(&connector) }))
    }

    /// Applies `change` to the tags of whatever has this ARN.
    fn tags(
        &self,
        ctx: &RequestContext,
        arn: &str,
        change: impl FnOnce(&mut BTreeMap<String, String>) -> Result<(), CloudError>,
    ) -> Result<BTreeMap<String, String>, CloudError> {
        for (kind, member) in [
            (SERVICE, "ServiceArn"),
            (CONNECTION, "ConnectionArn"),
            (SCALING, "AutoScalingConfigurationArn"),
            (CONNECTOR, "VpcConnectorArn"),
        ] {
            let Some(mut record) = self.all(ctx, kind).into_iter().find(|v| v[member] == arn)
            else {
                continue;
            };
            let mut tags: BTreeMap<String, String> = record["_tags"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect();
            change(&mut tags)?;
            record["_tags"] = json!(tags);
            self.put(ctx, kind, arn, &record)?;
            return Ok(tags);
        }
        Err(missing(arn))
    }

    fn serve(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        match op {
            "CreateService" => self.create_service(ctx, body),
            "DescribeService" => {
                let s = self.settle(ctx, self.service(ctx, body)?)?;
                Ok(json!({ "Service": public(&s) }))
            }
            "UpdateService" => self.update_service(ctx, body),
            "PauseService" => {
                let s = self.service(ctx, body)?;
                Self::require(&s, &["RUNNING"])?;
                self.start(ctx, s, "PAUSE_SERVICE", "PAUSED")
            }
            "ResumeService" => {
                let s = self.service(ctx, body)?;
                Self::require(&s, &["PAUSED"])?;
                self.start(ctx, s, "RESUME_SERVICE", "RUNNING")
            }
            "DeleteService" => {
                let s = self.service(ctx, body)?;
                Self::require(&s, &["RUNNING", "PAUSED", "CREATE_FAILED", "DELETE_FAILED"])?;
                self.start(ctx, s, "DELETE_SERVICE", "DELETED")
            }
            "StartDeployment" => {
                let s = self.service(ctx, body)?;
                Self::require(&s, &["RUNNING"])?;
                let out = self.start(ctx, s, "START_DEPLOYMENT", "RUNNING")?;
                Ok(json!({ "OperationId": out["OperationId"] }))
            }
            "ListServices" => {
                let list = self
                    .live_services(ctx)?
                    .iter()
                    .map(|s| {
                        pick(
                            s,
                            &[
                                "ServiceName",
                                "ServiceId",
                                "ServiceArn",
                                "ServiceUrl",
                                "CreatedAt",
                                "UpdatedAt",
                                "Status",
                            ],
                        )
                    })
                    .collect();
                page(body, "ServiceSummaryList", list)
            }
            "ListOperations" => {
                let s = self.settle(ctx, self.service(ctx, body)?)?;
                let ops = s["_operations"].as_array().cloned().unwrap_or_default();
                page(body, "OperationSummaryList", ops)
            }
            "CreateConnection" => self.create_connection(ctx, body),
            "ListConnections" => {
                let name = body["ConnectionName"].as_str();
                let list = self
                    .all(ctx, CONNECTION)
                    .iter()
                    .filter(|c| name.is_none_or(|n| c["ConnectionName"] == n))
                    .map(public)
                    .collect();
                page(body, "ConnectionSummaryList", list)
            }
            "DeleteConnection" => {
                let arn = text(body, "ConnectionArn");
                let mut c = self.get(ctx, CONNECTION, "ConnectionArn", arn)?;
                if self.all(ctx, SERVICE).iter().any(|s| {
                    s["Status"] != "DELETED"
                        && s["_settles_to"] != "DELETED"
                        && s["SourceConfiguration"]["AuthenticationConfiguration"]["ConnectionArn"]
                            == arn
                }) {
                    return Err(invalid("A service uses the connection."));
                }
                self.records
                    .delete(&ctx.sandbox, &Self::key(ctx, CONNECTION, arn));
                c["Status"] = json!("DELETED");
                Ok(json!({ "Connection": public(&c) }))
            }
            "CreateAutoScalingConfiguration" => self.create_scaling(ctx, body),
            "DescribeAutoScalingConfiguration" => {
                let arn = text(body, "AutoScalingConfigurationArn");
                let c = self.get(ctx, SCALING, "AutoScalingConfigurationArn", arn)?;
                Ok(json!({ "AutoScalingConfiguration": self.scaling_out(ctx, &c)? }))
            }
            "DeleteAutoScalingConfiguration" => self.delete_scaling(ctx, body),
            "UpdateDefaultAutoScalingConfiguration" => self.set_default(ctx, body),
            "ListAutoScalingConfigurations" => {
                let name = body["AutoScalingConfigurationName"].as_str();
                let latest = body["LatestOnly"] != false;
                let mut list = Vec::new();
                for c in self.all(ctx, SCALING) {
                    let out = self.scaling_out(ctx, &c)?;
                    if c["Status"] == ACTIVE
                        && name.is_none_or(|n| c["AutoScalingConfigurationName"] == n)
                        && (!latest || out["Latest"] == true)
                    {
                        list.push(pick(
                            &out,
                            &[
                                "AutoScalingConfigurationArn",
                                "AutoScalingConfigurationName",
                                "AutoScalingConfigurationRevision",
                                "Status",
                                "CreatedAt",
                                "HasAssociatedService",
                                "IsDefault",
                            ],
                        ));
                    }
                }
                page(body, "AutoScalingConfigurationSummaryList", list)
            }
            "ListServicesForAutoScalingConfiguration" => {
                let arn = text(body, "AutoScalingConfigurationArn");
                self.get(ctx, SCALING, "AutoScalingConfigurationArn", arn)?;
                page(body, "ServiceArnList", self.services_using(ctx, arn))
            }
            "CreateVpcConnector" => self.create_connector(ctx, body),
            "DescribeVpcConnector" => {
                let c = self.get(
                    ctx,
                    CONNECTOR,
                    "VpcConnectorArn",
                    text(body, "VpcConnectorArn"),
                )?;
                Ok(json!({ "VpcConnector": public(&c) }))
            }
            "ListVpcConnectors" => {
                let list = self
                    .all(ctx, CONNECTOR)
                    .iter()
                    .filter(|c| c["Status"] == "ACTIVE")
                    .map(public)
                    .collect();
                page(body, "VpcConnectors", list)
            }
            "DeleteVpcConnector" => {
                let arn = text(body, "VpcConnectorArn");
                let mut c = self.get(ctx, CONNECTOR, "VpcConnectorArn", arn)?;
                if c["Status"] != "ACTIVE" {
                    return Err(missing(arn));
                }
                if self.all(ctx, SERVICE).iter().any(|s| {
                    s["Status"] != "DELETED"
                        && s["_settles_to"] != "DELETED"
                        && s["NetworkConfiguration"]["EgressConfiguration"]["VpcConnectorArn"]
                            == arn
                }) {
                    return Err(invalid("A service uses the VPC connector."));
                }
                c["Status"] = json!("INACTIVE");
                c["DeletedAt"] = json!(self.now());
                self.put(ctx, CONNECTOR, arn, &c)?;
                Ok(json!({ "VpcConnector": public(&c) }))
            }
            "TagResource" => {
                self.tags(ctx, text(body, "ResourceArn"), |t| {
                    tags_of(&body["Tags"], t)
                })?;
                Ok(json!({}))
            }
            "UntagResource" => {
                self.tags(ctx, text(body, "ResourceArn"), |t| {
                    for k in body["TagKeys"].as_array().into_iter().flatten() {
                        t.remove(k.as_str().unwrap_or_default());
                    }
                    Ok(())
                })?;
                Ok(json!({}))
            }
            "ListTagsForResource" => {
                let tags = self.tags(ctx, text(body, "ResourceArn"), |_| Ok(()))?;
                Ok(json!({"Tags": tags.iter()
                    .map(|(k, v)| json!({"Key": k, "Value": v}))
                    .collect::<Vec<_>>()}))
            }
            name => Err(CloudError::not_implemented("apprunner", name)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for AppRunner {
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
        Ok(OpOutput::json(self.serve(ctx, meta.name, &input.body)?))
    }
}
