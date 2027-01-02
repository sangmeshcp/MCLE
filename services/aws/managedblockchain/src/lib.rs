#![forbid(unsafe_code)]
//! Managed Blockchain: Hyperledger Fabric networks, members, peer nodes and accessors, as
//! records. No ledger runs.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const NETWORK: &str = "networks";
const MEMBER: &str = "members";
const NODE: &str = "nodes";
const ACCESSOR: &str = "accessors";

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Blockchain {
        host: host.clone(),
        records: Store::new(host.state.clone(), "managedblockchain"),
        lock: Mutex::new(()),
    })
}

struct Blockchain {
    host: Host,
    /// Keys are `{account}/{region}/{kind}/{id}`.
    records: Store<Value>,
    lock: Mutex<()>,
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

fn exists(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message.into()).with_code("ResourceAlreadyExistsException")
}

fn required<'a>(b: &'a Value, member: &str) -> Result<&'a str, CloudError> {
    b[member]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{member} is required")))
}

struct Place {
    sb: SandboxId,
    account: String,
    region: String,
    prefix: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            prefix: format!("{account}/{region}"),
            account,
            region,
        }
    }

    fn arn(&self, kind: &str, id: &str) -> String {
        let (region, account) = (&self.region, &self.account);
        // Networks belong to no account.
        match kind {
            NETWORK => format!("arn:aws:managedblockchain:{region}::networks/{id}"),
            _ => format!("arn:aws:managedblockchain:{region}:{account}:{kind}/{id}"),
        }
    }
}

fn view(record: &Value) -> Value {
    let mut out = record.clone();
    if let Some(m) = out.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    out
}

fn add_tags(given: &Value, into: &mut Map<String, Value>) -> Result<(), CloudError> {
    into.extend(given.as_object().cloned().unwrap_or_default());
    if into.len() > 50 {
        return Err(
            CloudError::invalid("A resource takes up to 50 tags").with_code("TooManyTagsException")
        );
    }
    Ok(())
}

/// Whether any `Enabled` under `v` is true.
fn publishes(v: &Value) -> bool {
    v.as_object().is_some_and(|m| {
        m.iter()
            .any(|(k, v)| (k == "Enabled" && *v == true) || publishes(v))
    })
}

fn check_member(m: &Value) -> Result<(), CloudError> {
    required(m, "Name")?;
    let fabric = &m["FrameworkConfiguration"]["Fabric"];
    required(fabric, "AdminUsername")?;
    let password = required(fabric, "AdminPassword")?;
    let strong = (8..=32).contains(&password.len())
        && password.chars().any(|c| c.is_ascii_lowercase())
        && password.chars().any(|c| c.is_ascii_uppercase())
        && password.chars().any(|c| c.is_ascii_digit())
        && !password.chars().any(|c| "'\"\\@/ ".contains(c));
    if !strong {
        return Err(invalid(
            "AdminPassword does not meet the password requirements",
        ));
    }
    if !m["KmsKeyArn"].is_null() || publishes(&m["LogPublishingConfiguration"]) {
        return Err(invalid(
            "MCLE supports neither log publishing nor customer KMS keys",
        ));
    }
    Ok(())
}

/// A page of `items`, each cut to the members a summary has.
fn page(
    input: &OpInput,
    member: &str,
    max: usize,
    items: Vec<Value>,
    summary: &[&str],
) -> Result<Value, CloudError> {
    let size = match input.query("maxResults") {
        None => max,
        Some(n) => n
            .parse()
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| invalid(format!("maxResults must be from 1 to {max}")))?,
    };
    let start: usize = match input.query("nextToken") {
        None => 0,
        Some(t) => t.parse().map_err(|_| invalid("Invalid nextToken"))?,
    };
    let total = items.len();
    let taken: Vec<Value> = items
        .into_iter()
        .skip(start)
        .take(size)
        .map(|r| {
            let mut out = view(&r);
            if let Some(m) = out.as_object_mut() {
                m.retain(|k, _| summary.contains(&k.as_str()));
            }
            out
        })
        .collect();
    let end = start + taken.len();
    let mut out = json!({ member: taken });
    if end < total {
        out["NextToken"] = json!(end.to_string());
    }
    Ok(out)
}

impl Blockchain {
    fn id(&self, prefix: &str) -> String {
        format!(
            "{prefix}-{}",
            self.host
                .ids
                .pick_alphabet(26, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")
        )
    }

    fn now(&self) -> String {
        let t = self.host.clock.now();
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second()
        )
    }

    fn all(&self, p: &Place, kind: &str) -> Vec<Value> {
        self.records
            .list(&p.sb, &format!("{}/{kind}/", p.prefix))
            .into_iter()
            .map(|(_, r)| r)
            .collect()
    }

    fn load(&self, p: &Place, kind: &str, id: &str) -> Result<Value, CloudError> {
        self.records
            .get(&p.sb, &format!("{}/{kind}/{id}", p.prefix))
            .ok_or_else(|| missing(format!("{id} was not found")))
    }

    fn save(&self, p: &Place, kind: &str, record: &Value) -> Result<(), CloudError> {
        let id = record["Id"].as_str().unwrap_or_default();
        self.records
            .put(&p.sb, &format!("{}/{kind}/{id}", p.prefix), record)
    }

    fn remove(&self, p: &Place, kind: &str, id: &str) {
        self.records
            .delete(&p.sb, &format!("{}/{kind}/{id}", p.prefix));
    }

    /// A member or node of `network`.
    fn of_network(
        &self,
        p: &Place,
        kind: &str,
        network: &str,
        id: &str,
    ) -> Result<Value, CloudError> {
        self.load(p, kind, id)
            .ok()
            .filter(|r| r["NetworkId"] == network)
            .ok_or_else(|| missing(format!("{id} was not found")))
    }

    fn new_record(&self, p: &Place, kind: &str, prefix: &str) -> Value {
        let id = self.id(prefix);
        json!({
            "Id": id,
            "Arn": p.arn(kind, &id),
            "Status": "AVAILABLE",
            "CreationDate": self.now(),
            "Tags": {},
        })
    }

    fn tag(&self, record: &mut Value, given: &Value) -> Result<(), CloudError> {
        let mut tags = record["Tags"].as_object().cloned().unwrap_or_default();
        add_tags(given, &mut tags)?;
        record["Tags"] = Value::Object(tags);
        Ok(())
    }

    /// The answer given to an earlier request with the same token.
    fn repeated(&self, p: &Place, kind: &str, b: &Value) -> Result<Option<Value>, CloudError> {
        let token = required(b, "ClientRequestToken")?;
        Ok(self.all(p, kind).into_iter().find(|r| r["_token"] == token))
    }

    fn create_network(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        if let Some(made) = self.repeated(p, NETWORK, b)? {
            return Ok(json!({"NetworkId": made["Id"], "MemberId": made["_member"]}));
        }
        let name = required(b, "Name")?;
        if required(b, "Framework")? != "HYPERLEDGER_FABRIC" {
            return Err(invalid("Only HYPERLEDGER_FABRIC networks can be created"));
        }
        let version = required(b, "FrameworkVersion")?;
        let edition = required(&b["FrameworkConfiguration"]["Fabric"], "Edition")?;
        if !["STARTER", "STANDARD"].contains(&edition) {
            return Err(invalid("Edition must be STARTER or STANDARD"));
        }
        if !b["VotingPolicy"].is_object() {
            return Err(invalid("VotingPolicy is required"));
        }
        check_member(&b["MemberConfiguration"])?;
        if self.all(p, NETWORK).iter().any(|n| n["Name"] == name) {
            return Err(exists(format!("A network named {name} already exists")));
        }
        let mut network = self.new_record(p, NETWORK, "n");
        let mut member = self.new_record(p, MEMBER, "m");
        self.tag(&mut network, &b["Tags"])?;
        self.tag(&mut member, &b["MemberConfiguration"]["Tags"])?;
        network["Name"] = json!(name);
        network["Framework"] = json!("HYPERLEDGER_FABRIC");
        network["FrameworkVersion"] = json!(version);
        network["FrameworkAttributes"] = json!({"Fabric": {"Edition": edition}});
        network["VotingPolicy"] = b["VotingPolicy"].clone();
        network["_token"] = b["ClientRequestToken"].clone();
        network["_member"] = member["Id"].clone();
        member["NetworkId"] = network["Id"].clone();
        member["Name"] = b["MemberConfiguration"]["Name"].clone();
        member["FrameworkAttributes"] = json!({"Fabric": {
            "AdminUsername": b["MemberConfiguration"]["FrameworkConfiguration"]["Fabric"]["AdminUsername"],
        }});
        member["IsOwned"] = json!(true);
        for (from, record) in [
            (&b["Description"], &mut network),
            (&b["MemberConfiguration"]["Description"], &mut member),
        ] {
            if !from.is_null() {
                record["Description"] = from.clone();
            }
        }
        self.save(p, NETWORK, &network)?;
        self.save(p, MEMBER, &member)?;
        Ok(json!({"NetworkId": network["Id"], "MemberId": member["Id"]}))
    }

    fn create_node(&self, p: &Place, network: &str, b: &Value) -> Result<Value, CloudError> {
        self.load(p, NETWORK, network)?;
        if let Some(made) = self.repeated(p, NODE, b)? {
            return Ok(json!({"NodeId": made["Id"]}));
        }
        let member = required(b, "MemberId")?;
        self.of_network(p, MEMBER, network, member)?;
        let config = &b["NodeConfiguration"];
        let instance = required(config, "InstanceType")?;
        if publishes(&config["LogPublishingConfiguration"]) {
            return Err(invalid("MCLE does not support log publishing"));
        }
        let mut node = self.new_record(p, NODE, "nd");
        self.tag(&mut node, &b["Tags"])?;
        node["NetworkId"] = json!(network);
        node["MemberId"] = json!(member);
        node["InstanceType"] = json!(instance);
        node["AvailabilityZone"] = json!(config["AvailabilityZone"]
            .as_str()
            .map_or_else(|| format!("{}a", p.region), str::to_string));
        node["StateDB"] = json!(config["StateDB"].as_str().unwrap_or("CouchDB"));
        node["_token"] = b["ClientRequestToken"].clone();
        self.save(p, NODE, &node)?;
        Ok(json!({"NodeId": node["Id"]}))
    }

    /// Deleting the last member deletes the network.
    fn delete_member(&self, p: &Place, network: &str, id: &str) -> Result<Value, CloudError> {
        self.of_network(p, MEMBER, network, id)?;
        for node in self.all(p, NODE) {
            if node["MemberId"] == id {
                self.remove(p, NODE, node["Id"].as_str().unwrap_or_default());
            }
        }
        self.remove(p, MEMBER, id);
        if !self
            .all(p, MEMBER)
            .iter()
            .any(|m| m["NetworkId"] == network)
        {
            self.remove(p, NETWORK, network);
        }
        Ok(json!({}))
    }

    fn create_accessor(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let answer = |a: &Value| {
            let mut out = json!({"AccessorId": a["Id"], "BillingToken": a["BillingToken"]});
            if !a["NetworkType"].is_null() {
                out["NetworkType"] = a["NetworkType"].clone();
            }
            out
        };
        if let Some(made) = self.repeated(p, ACCESSOR, b)? {
            return Ok(answer(&made));
        }
        if required(b, "AccessorType")? != "BILLING_TOKEN" {
            return Err(invalid("AccessorType must be BILLING_TOKEN"));
        }
        let mut accessor = self.new_record(p, ACCESSOR, "ac");
        self.tag(&mut accessor, &b["Tags"])?;
        accessor["Type"] = json!("BILLING_TOKEN");
        accessor["BillingToken"] = json!(self
            .host
            .ids
            .pick_alphabet(42, b"abcdefghijklmnopqrstuvwxyz0123456789"));
        if !b["NetworkType"].is_null() {
            accessor["NetworkType"] = b["NetworkType"].clone();
        }
        accessor["_token"] = b["ClientRequestToken"].clone();
        self.save(p, ACCESSOR, &accessor)?;
        Ok(answer(&accessor))
    }

    fn tagged(&self, p: &Place, arn: &str) -> Result<(&'static str, Value), CloudError> {
        [NETWORK, MEMBER, NODE, ACCESSOR]
            .into_iter()
            .find_map(|kind| {
                let id = arn.rsplit('/').next()?;
                let record = self.load(p, kind, id).ok()?;
                (record["Arn"] == arn).then_some((kind, record))
            })
            .ok_or_else(|| missing(format!("{arn} was not found")))
    }

    fn call(&self, p: &Place, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let b = &input.body;
        let param =
            |name: &str| mcle_sdk::util::percent_decode(input.param(name).unwrap_or_default());
        let network = param("NetworkId");
        let member = param("MemberId");
        let node = param("NodeId");
        let accessor = param("AccessorId");
        let matches = |r: &Value, query: &str, field: &str| {
            input.query(query).is_none_or(|want| r[field] == want)
        };
        Ok(match op {
            "CreateNetwork" => self.create_network(p, b)?,
            "GetNetwork" => json!({"Network": view(&self.load(p, NETWORK, &network)?)}),
            "ListNetworks" => {
                let mut found = self.all(p, NETWORK);
                found.retain(|r| {
                    matches(r, "name", "Name")
                        && matches(r, "framework", "Framework")
                        && matches(r, "status", "Status")
                });
                let summary = [
                    "Id",
                    "Name",
                    "Description",
                    "Framework",
                    "FrameworkVersion",
                    "Status",
                    "CreationDate",
                    "Arn",
                ];
                page(input, "Networks", 10, found, &summary)?
            }
            "GetMember" => {
                let found = self.of_network(p, MEMBER, &network, &member)?;
                let mut out = view(&found);
                if let Some(m) = out.as_object_mut() {
                    m.remove("IsOwned");
                }
                json!({ "Member": out })
            }
            "ListMembers" => {
                self.load(p, NETWORK, &network)?;
                let mut found = self.all(p, MEMBER);
                found.retain(|r| {
                    r["NetworkId"] == network.as_str()
                        && matches(r, "name", "Name")
                        && matches(r, "status", "Status")
                        && input.query("isOwned") != Some("false")
                });
                let summary = [
                    "Id",
                    "Name",
                    "Description",
                    "Status",
                    "CreationDate",
                    "IsOwned",
                    "Arn",
                ];
                page(input, "Members", 20, found, &summary)?
            }
            "DeleteMember" => self.delete_member(p, &network, &member)?,
            "CreateNode" => self.create_node(p, &network, b)?,
            "GetNode" => {
                let found = self.of_network(p, NODE, &network, &node)?;
                json!({"Node": view(&found)})
            }
            "ListNodes" => {
                self.load(p, NETWORK, &network)?;
                let mut found = self.all(p, NODE);
                found.retain(|r| {
                    r["NetworkId"] == network.as_str()
                        && matches(r, "memberId", "MemberId")
                        && matches(r, "status", "Status")
                });
                let summary = [
                    "Id",
                    "Status",
                    "CreationDate",
                    "AvailabilityZone",
                    "InstanceType",
                    "Arn",
                ];
                page(input, "Nodes", 20, found, &summary)?
            }
            "DeleteNode" => {
                self.of_network(p, NODE, &network, &node)?;
                self.remove(p, NODE, &node);
                json!({})
            }
            "CreateAccessor" => self.create_accessor(p, b)?,
            "GetAccessor" => json!({"Accessor": view(&self.load(p, ACCESSOR, &accessor)?)}),
            "ListAccessors" => {
                let mut found = self.all(p, ACCESSOR);
                found.retain(|r| matches(r, "networkType", "NetworkType"));
                let summary = ["Id", "Type", "Status", "CreationDate", "Arn", "NetworkType"];
                page(input, "Accessors", 50, found, &summary)?
            }
            "DeleteAccessor" => {
                self.load(p, ACCESSOR, &accessor)?;
                self.remove(p, ACCESSOR, &accessor);
                json!({})
            }
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                let (kind, mut record) = self.tagged(p, &param("ResourceArn"))?;
                if op == "ListTagsForResource" {
                    return Ok(json!({"Tags": record["Tags"]}));
                }
                if op == "TagResource" {
                    self.tag(&mut record, &b["Tags"])?;
                } else if let Some(tags) = record["Tags"].as_object_mut() {
                    for (k, v) in &input.query {
                        if k == "tagKeys" {
                            tags.remove(v);
                        }
                    }
                }
                self.save(p, kind, &record)?;
                json!({})
            }
            other => return Err(CloudError::not_implemented("managedblockchain", other)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Blockchain {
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
        self.call(&Place::of(ctx), meta.name, &input)
            .map(OpOutput::json)
    }
}
