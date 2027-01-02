#![forbid(unsafe_code)]

//! Transfer Family as a control plane: servers, service-managed users, their SSH keys and
//! tags. No SFTP, FTP, FTPS or AS2 endpoint listens.

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const SERVER_MEMBERS: [&str; 16] = [
    "Certificate",
    "Domain",
    "EndpointDetails",
    "EndpointType",
    "IdentityProviderDetails",
    "IdentityProviderType",
    "LoggingRole",
    "PostAuthenticationLoginBanner",
    "PreAuthenticationLoginBanner",
    "Protocols",
    "ProtocolDetails",
    "SecurityPolicyName",
    "StructuredLogDestinations",
    "S3StorageOptions",
    "IpAddressType",
    "Tags",
];

const USER_MEMBERS: [&str; 7] = [
    "HomeDirectory",
    "HomeDirectoryType",
    "HomeDirectoryMappings",
    "Policy",
    "PosixProfile",
    "Role",
    "Tags",
];

pub struct Transfer {
    host: Host,
    servers: Store<Value>,
    /// Users at `account/region/server/user`.
    users: Store<Value>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Transfer {
        host: host.clone(),
        servers: Store::new(host.state.clone(), "transfer-servers"),
        users: Store::new(host.state.clone(), "transfer-users"),
        lock: Mutex::new(()),
    })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ResourceNotFoundException")
}

fn exists(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ResourceExistsException")
}

/// The key as `type base64`, which its blob must agree with.
fn ssh_key(body: &str) -> Result<String, CloudError> {
    let mut words = body.split_whitespace();
    let (kind, data) = (
        words.next().unwrap_or_default(),
        words.next().unwrap_or_default(),
    );
    let known = kind == "ssh-rsa" || kind == "ssh-ed25519" || kind.starts_with("ecdsa-sha2-");
    let agrees = B64.decode(data).is_ok_and(|blob| {
        blob.get(4..4 + kind.len()) == Some(kind.as_bytes())
            && blob.get(..4) == Some((kind.len() as u32).to_be_bytes().as_slice())
    });
    if !known || !agrees {
        return Err(invalid("Unsupported or invalid SSH public key format"));
    }
    Ok(format!("{kind} {data}"))
}

fn merge_tags(record: &mut Value, add: &Value) -> Result<(), CloudError> {
    let mut tags = record["Tags"].as_array().cloned().unwrap_or_default();
    for t in add.as_array().into_iter().flatten() {
        let key = t["Key"].as_str().unwrap_or_default();
        if key.is_empty() || key.starts_with("aws:") {
            return Err(invalid("Invalid tag key"));
        }
        tags.retain(|have| have["Key"] != key);
        tags.push(t.clone());
    }
    if tags.len() > 50 {
        return Err(invalid("at most 50 tags"));
    }
    record["Tags"] = json!(tags);
    Ok(())
}

fn check_server(server: &Value) -> Result<(), CloudError> {
    let one_of = |member: &str, allowed: &[&str]| match server[member].as_str() {
        Some(v) if allowed.contains(&v) => Ok(()),
        _ => Err(invalid(format!("Invalid {member}"))),
    };
    one_of("Domain", &["S3", "EFS"])?;
    one_of("EndpointType", &["PUBLIC", "VPC", "VPC_ENDPOINT"])?;
    one_of(
        "IdentityProviderType",
        &[
            "SERVICE_MANAGED",
            "API_GATEWAY",
            "AWS_DIRECTORY_SERVICE",
            "AWS_LAMBDA",
        ],
    )?;
    let protocols = server["Protocols"]
        .as_array()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| invalid("Protocols is empty"))?;
    if protocols
        .iter()
        .any(|p| !["SFTP", "FTP", "FTPS", "AS2"].contains(&p.as_str().unwrap_or_default()))
    {
        return Err(invalid("Invalid protocol"));
    }
    let uses = |p: &str| protocols.iter().any(|v| v == p);
    if uses("FTPS") && server["Certificate"].as_str().is_none() {
        return Err(invalid("FTPS needs a Certificate"));
    }
    if uses("FTP") && server["EndpointType"] != "VPC" {
        return Err(invalid("FTP needs a VPC endpoint"));
    }
    let provider = &server["IdentityProviderDetails"];
    let needs = match server["IdentityProviderType"].as_str() {
        Some("API_GATEWAY") => Some("Url"),
        Some("AWS_LAMBDA") => Some("Function"),
        Some("AWS_DIRECTORY_SERVICE") => Some("DirectoryId"),
        _ => None,
    };
    if needs.is_some_and(|m| provider[m].as_str().is_none()) {
        return Err(invalid(format!(
            "IdentityProviderDetails.{} is required",
            needs.unwrap_or_default()
        )));
    }
    Ok(())
}

fn check_user(user: &Value) -> Result<(), CloudError> {
    if !user["Role"]
        .as_str()
        .is_some_and(|r| r.starts_with("arn:aws:iam::") && r.contains(":role/"))
    {
        return Err(invalid("Role must be an IAM role ARN"));
    }
    let mapped = user["HomeDirectoryMappings"]
        .as_array()
        .is_some_and(|m| !m.is_empty());
    if (user["HomeDirectoryType"] == "LOGICAL") != mapped {
        return Err(invalid(
            "HomeDirectoryMappings go with HomeDirectoryType LOGICAL",
        ));
    }
    Ok(())
}

struct Place<'a> {
    ctx: &'a RequestContext,
    account: String,
    region: String,
}

impl Place<'_> {
    fn prefix(&self) -> String {
        format!("{}/{}/", self.account, self.region)
    }

    fn arn(&self, rest: &str) -> String {
        format!("arn:aws:transfer:{}:{}:{rest}", self.region, self.account)
    }
}

impl Transfer {
    fn id(&self, prefix: &str) -> String {
        format!(
            "{prefix}-{}",
            &self.host.ids.uuid().simple().to_string()[..17]
        )
    }

    fn server(&self, p: &Place, id: &str) -> Result<Value, CloudError> {
        self.servers
            .get(&p.ctx.sandbox, &format!("{}{id}", p.prefix()))
            .ok_or_else(|| missing(format!("Unknown server: {id}")))
    }

    fn save_server(&self, p: &Place, server: &Value) -> Result<(), CloudError> {
        let key = format!(
            "{}{}",
            p.prefix(),
            server["ServerId"].as_str().unwrap_or_default()
        );
        self.servers.put(&p.ctx.sandbox, &key, server)?;
        Ok(())
    }

    fn users_of(&self, p: &Place, server: &str) -> Vec<Value> {
        self.users
            .list(&p.ctx.sandbox, &format!("{}{server}/", p.prefix()))
            .into_iter()
            .map(|(_, u)| u)
            .collect()
    }

    fn user(&self, p: &Place, server: &str, name: &str) -> Result<Value, CloudError> {
        self.server(p, server)?;
        self.users
            .get(&p.ctx.sandbox, &format!("{}{server}/{name}", p.prefix()))
            .ok_or_else(|| missing(format!("Unknown user: {name}")))
    }

    fn save_user(&self, p: &Place, server: &str, user: &Value) -> Result<(), CloudError> {
        let name = user["UserName"].as_str().unwrap_or_default();
        let key = format!("{}{server}/{name}", p.prefix());
        self.users.put(&p.ctx.sandbox, &key, user)?;
        Ok(())
    }

    fn page(body: &Value, items: Vec<Value>, member: &str) -> Result<Value, CloudError> {
        let from = match body["NextToken"].as_str() {
            None => 0,
            Some(t) => t
                .parse::<usize>()
                .ok()
                .filter(|n| *n <= items.len())
                .ok_or_else(|| {
                    CloudError::invalid("Invalid NextToken").with_code("InvalidNextTokenException")
                })?,
        };
        let size = body["MaxResults"]
            .as_u64()
            .map_or(1000, |n| (n as usize).clamp(1, 1000));
        let total = items.len();
        let mut out = json!({});
        out[member] = items.into_iter().skip(from).take(size).collect();
        if from + size < total {
            out["NextToken"] = json!((from + size).to_string());
        }
        Ok(out)
    }

    /// The server or user an ARN names, and how to store it again.
    fn tagged(&self, p: &Place, body: &Value) -> Result<(Value, Option<String>), CloudError> {
        let arn = body["Arn"]
            .as_str()
            .ok_or_else(|| invalid("Arn is required"))?
            // A client that never learned its account leaves it out of the ARN.
            .replacen(
                &format!(":{}::", p.region),
                &format!(":{}:{}:", p.region, p.account),
                1,
            );
        if let Some(id) = arn.strip_prefix(&p.arn("server/")) {
            return Ok((self.server(p, id)?, None));
        }
        let (server, name) = arn
            .strip_prefix(&p.arn("user/"))
            .and_then(|r| r.split_once('/'))
            .ok_or_else(|| missing(format!("Unknown resource: {arn}")))?;
        Ok((self.user(p, server, name)?, Some(server.to_string())))
    }

    fn run(&self, p: &Place, op: &str, body: &Value) -> Result<Value, CloudError> {
        let sandbox = &p.ctx.sandbox;
        let text = |member: &str| {
            body[member]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid(format!("{member} is required")))
        };
        let refuse = || {
            for member in ["HostKey", "WorkflowDetails"] {
                if !body[member].is_null() {
                    return Err(invalid(format!("MCLE does not support {member}")));
                }
            }
            Ok(())
        };
        Ok(match op {
            "CreateServer" => {
                refuse()?;
                let id = self.id("s");
                let mut server = json!({
                    "ServerId": id,
                    "Arn": p.arn(&format!("server/{id}")),
                    "Domain": "S3",
                    "EndpointType": "PUBLIC",
                    "IdentityProviderType": "SERVICE_MANAGED",
                    "Protocols": ["SFTP"],
                    "SecurityPolicyName": "TransferSecurityPolicy-2018-11",
                    "State": "ONLINE",
                    "Tags": [],
                });
                for m in SERVER_MEMBERS {
                    if m != "Tags" && !body[m].is_null() {
                        server[m] = body[m].clone();
                    }
                }
                check_server(&server)?;
                merge_tags(&mut server, &body["Tags"])?;
                self.save_server(p, &server)?;
                json!({ "ServerId": id })
            }
            "DescribeServer" => {
                let mut server = self.server(p, text("ServerId")?)?;
                server["UserCount"] = json!(self.users_of(p, text("ServerId")?).len());
                json!({ "Server": server })
            }
            "UpdateServer" => {
                refuse()?;
                let mut server = self.server(p, text("ServerId")?)?;
                for m in SERVER_MEMBERS {
                    let fixed = matches!(m, "Tags" | "Domain" | "IdentityProviderType");
                    if !fixed && !body[m].is_null() {
                        server[m] = body[m].clone();
                    }
                }
                check_server(&server)?;
                self.save_server(p, &server)?;
                json!({ "ServerId": server["ServerId"] })
            }
            "StartServer" | "StopServer" => {
                let mut server = self.server(p, text("ServerId")?)?;
                server["State"] = json!(match op {
                    "StartServer" => "ONLINE",
                    _ => "OFFLINE",
                });
                self.save_server(p, &server)?;
                json!({})
            }
            "DeleteServer" => {
                let id = text("ServerId")?;
                self.server(p, id)?;
                for (k, _) in self.users.list(sandbox, &format!("{}{id}/", p.prefix())) {
                    self.users.delete(sandbox, &k);
                }
                self.servers.delete(sandbox, &format!("{}{id}", p.prefix()));
                json!({})
            }
            "ListServers" => {
                let items = self
                    .servers
                    .list(sandbox, &p.prefix())
                    .into_iter()
                    .map(|(_, s)| {
                        let id = s["ServerId"].as_str().unwrap_or_default();
                        json!({
                            "Arn": s["Arn"],
                            "ServerId": id,
                            "Domain": s["Domain"],
                            "EndpointType": s["EndpointType"],
                            "IdentityProviderType": s["IdentityProviderType"],
                            "LoggingRole": s["LoggingRole"],
                            "State": s["State"],
                            "UserCount": self.users_of(p, id).len(),
                        })
                    })
                    .collect();
                Self::page(body, items, "Servers")?
            }
            "CreateUser" => {
                let server_id = text("ServerId")?;
                let server = self.server(p, server_id)?;
                if server["IdentityProviderType"] != "SERVICE_MANAGED" {
                    return Err(invalid(
                        "users are added only to servers with service-managed identities",
                    ));
                }
                let name = text("UserName")?;
                let ok = (3..=100).contains(&name.len())
                    && name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-@.".contains(c));
                if !ok {
                    return Err(invalid(format!("Invalid user name: {name}")));
                }
                if self.user(p, server_id, name).is_ok() {
                    return Err(exists(format!("User {name} already exists")));
                }
                let mut user = json!({
                    "UserName": name,
                    "Arn": p.arn(&format!("user/{server_id}/{name}")),
                    "HomeDirectoryType": "PATH",
                    "SshPublicKeys": [],
                    "Tags": [],
                });
                for m in USER_MEMBERS {
                    if m != "Tags" && !body[m].is_null() {
                        user[m] = body[m].clone();
                    }
                }
                check_user(&user)?;
                merge_tags(&mut user, &body["Tags"])?;
                if let Some(key) = body["SshPublicKeyBody"].as_str() {
                    user["SshPublicKeys"] = json!([{
                        "SshPublicKeyId": self.id("key"),
                        "SshPublicKeyBody": ssh_key(key)?,
                        "DateImported": self.host.clock.now().unix_timestamp(),
                    }]);
                }
                self.save_user(p, server_id, &user)?;
                json!({ "ServerId": server_id, "UserName": name })
            }
            "DescribeUser" => {
                let user = self.user(p, text("ServerId")?, text("UserName")?)?;
                json!({ "ServerId": body["ServerId"], "User": user })
            }
            "UpdateUser" => {
                let server = text("ServerId")?;
                let mut user = self.user(p, server, text("UserName")?)?;
                for m in USER_MEMBERS {
                    if m != "Tags" && !body[m].is_null() {
                        user[m] = body[m].clone();
                    }
                }
                check_user(&user)?;
                self.save_user(p, server, &user)?;
                json!({ "ServerId": server, "UserName": user["UserName"] })
            }
            "DeleteUser" => {
                let (server, name) = (text("ServerId")?, text("UserName")?);
                self.user(p, server, name)?;
                self.users
                    .delete(sandbox, &format!("{}{server}/{name}", p.prefix()));
                json!({})
            }
            "ListUsers" => {
                let server = text("ServerId")?;
                self.server(p, server)?;
                let items = self
                    .users_of(p, server)
                    .into_iter()
                    .map(|u| {
                        json!({
                            "Arn": u["Arn"],
                            "UserName": u["UserName"],
                            "HomeDirectory": u["HomeDirectory"],
                            "HomeDirectoryType": u["HomeDirectoryType"],
                            "Role": u["Role"],
                            "SshPublicKeyCount": u["SshPublicKeys"].as_array().map_or(0, Vec::len),
                        })
                    })
                    .collect();
                let mut out = Self::page(body, items, "Users")?;
                out["ServerId"] = json!(server);
                out
            }
            "ImportSshPublicKey" => {
                let (server, name) = (text("ServerId")?, text("UserName")?);
                let mut user = self.user(p, server, name)?;
                let key = ssh_key(text("SshPublicKeyBody")?)?;
                let mut keys = user["SshPublicKeys"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if keys.iter().any(|k| k["SshPublicKeyBody"] == key.as_str()) {
                    return Err(exists("the key is already imported"));
                }
                let id = self.id("key");
                keys.push(json!({
                    "SshPublicKeyId": id,
                    "SshPublicKeyBody": key,
                    "DateImported": self.host.clock.now().unix_timestamp(),
                }));
                user["SshPublicKeys"] = json!(keys);
                self.save_user(p, server, &user)?;
                json!({ "ServerId": server, "UserName": name, "SshPublicKeyId": id })
            }
            "DeleteSshPublicKey" => {
                let (server, name) = (text("ServerId")?, text("UserName")?);
                let mut user = self.user(p, server, name)?;
                let id = text("SshPublicKeyId")?;
                let mut keys = user["SshPublicKeys"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let before = keys.len();
                keys.retain(|k| k["SshPublicKeyId"] != id);
                if keys.len() == before {
                    return Err(missing(format!("Unknown key: {id}")));
                }
                user["SshPublicKeys"] = json!(keys);
                self.save_user(p, server, &user)?;
                json!({})
            }
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                let (mut record, server) = self.tagged(p, body)?;
                match op {
                    "ListTagsForResource" => {
                        let tags = record["Tags"].as_array().cloned().unwrap_or_default();
                        let mut out = Self::page(body, tags, "Tags")?;
                        out["Arn"] = record["Arn"].clone();
                        return Ok(out);
                    }
                    "TagResource" => merge_tags(&mut record, &body["Tags"])?,
                    _ => {
                        let keys = body["TagKeys"]
                            .as_array()
                            .ok_or_else(|| invalid("TagKeys is required"))?;
                        let left: Vec<Value> = record["Tags"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|t| !keys.contains(&t["Key"]))
                            .cloned()
                            .collect();
                        record["Tags"] = json!(left);
                    }
                }
                match server {
                    Some(server) => self.save_user(p, &server, &record)?,
                    None => self.save_server(p, &record)?,
                }
                json!({})
            }
            _ => return Err(CloudError::not_implemented(&p.ctx.service, &p.ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Transfer {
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
        let body: Value = match input.body {
            Value::Null => Value::Object(Map::new()),
            v => v,
        };
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let place = Place {
            ctx,
            account,
            region,
        };
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.run(&place, meta.name, &body).map(OpOutput::json)
    }
}
