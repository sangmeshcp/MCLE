use super::{encode, encode_key, fields, named, or_empty, Object, Reply, Seeder};
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Seed {
    region: Option<String>,
    /// A compartment OCID; the tenancy by default.
    compartment: Option<String>,
    #[serde(deserialize_with = "named")]
    buckets: Vec<Bucket>,
    #[serde(deserialize_with = "or_empty")]
    secrets: Vec<Secret>,
    #[serde(deserialize_with = "or_empty")]
    queues: Vec<String>,
    #[serde(deserialize_with = "or_empty")]
    topics: Vec<String>,
    #[serde(deserialize_with = "or_empty")]
    groups: Vec<String>,
    #[serde(deserialize_with = "named")]
    users: Vec<User>,
    #[serde(deserialize_with = "or_empty")]
    dynamic_groups: Vec<DynamicGroup>,
    #[serde(deserialize_with = "or_empty")]
    policies: Vec<Policy>,
    #[serde(deserialize_with = "or_empty")]
    functions: Vec<Function>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bucket {
    name: String,
    #[serde(default, deserialize_with = "or_empty")]
    objects: Vec<Object>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Secret {
    name: String,
    #[serde(deserialize_with = "super::text")]
    value: String,
    #[serde(default = "seed_name")]
    vault: String,
}

fn seed_name() -> String {
    "mcle-seed".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct User {
    name: String,
    #[serde(default, deserialize_with = "or_empty")]
    groups: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DynamicGroup {
    name: String,
    rule: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    name: String,
    statements: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Function {
    name: String,
    #[serde(default = "seed_name")]
    application: String,
    runtime: String,
    handler: String,
    code: String,
    #[serde(default, deserialize_with = "fields")]
    environment: BTreeMap<String, String>,
    #[serde(default = "memory")]
    memory: u32,
}

fn memory() -> u32 {
    128
}

struct Oci<'a> {
    s: &'a Seeder<'a>,
    region: String,
    tenancy: String,
    compartment: String,
}

impl Seed {
    pub fn objects(&self) -> impl Iterator<Item = &Object> {
        self.buckets.iter().flat_map(|b| &b.objects)
    }

    pub fn sources(&self) -> impl Iterator<Item = &str> {
        self.functions.iter().map(|f| f.code.as_str())
    }

    pub async fn apply(&self, s: &Seeder<'_>) -> Result<()> {
        if self.buckets.is_empty()
            && self.secrets.is_empty()
            && self.queues.is_empty()
            && self.topics.is_empty()
            && self.groups.is_empty()
            && self.users.is_empty()
            && self.dynamic_groups.is_empty()
            && self.policies.is_empty()
            && self.functions.is_empty()
        {
            return Ok(());
        }
        let tenancy = s.env("oci", "OCI_TENANCY").await?;
        let oci = Oci {
            s,
            region: match &self.region {
                Some(r) => r.clone(),
                None => s.env("oci", "OCI_REGION").await?,
            },
            compartment: self.compartment.clone().unwrap_or_else(|| tenancy.clone()),
            tenancy,
        };
        oci.buckets(&self.buckets).await?;
        for x in &self.secrets {
            oci.secret(x).await?;
        }
        for q in &self.queues {
            let body = json!({"compartmentId": oci.compartment, "displayName": q});
            oci.post(&oci.new_host("messaging"), "/20210201/queues", body)
                .await?;
        }
        for t in &self.topics {
            let body = json!({"compartmentId": oci.compartment, "name": t});
            oci.post(&oci.host("notification"), "/20181201/topics", body)
                .await?;
        }
        for g in &self.groups {
            oci.identity("groups", g, json!({})).await?;
        }
        for u in &self.users {
            let id = oci.identity("users", &u.name, json!({})).await?;
            let user = id.string("/id")?;
            for g in &u.groups {
                let group = oci.group(g).await?;
                let body = json!({"userId": user, "groupId": group});
                oci.post(
                    &oci.host("identity"),
                    "/20160918/userGroupMemberships",
                    body,
                )
                .await?;
            }
        }
        for g in &self.dynamic_groups {
            oci.identity("dynamicGroups", &g.name, json!({"matchingRule": g.rule}))
                .await?;
        }
        for f in &self.functions {
            oci.function(f).await?;
        }
        for p in &self.policies {
            let body = json!({"compartmentId": oci.compartment, "statements": p.statements});
            oci.identity("policies", &p.name, body).await?;
        }
        Ok(())
    }
}

impl Oci<'_> {
    fn host(&self, service: &str) -> String {
        format!("{service}.{}.oraclecloud.com", self.region)
    }

    /// Services added later put `oci` after the region.
    fn new_host(&self, service: &str) -> String {
        format!("{service}.{}.oci.oraclecloud.com", self.region)
    }

    async fn post(&self, host: &str, path: &str, body: Value) -> Result<Reply> {
        let name = ["name", "displayName", "secretName"]
            .iter()
            .find_map(|k| body[k].as_str())
            .unwrap_or_default();
        self.s
            .call(format!("oci {path} `{name}`"), "POST", path.into())
            .host(host)
            .json(&body)
            .send()
            .await
    }

    /// The first record of a list that `wanted` accepts.
    async fn find(
        &self,
        host: &str,
        path: &str,
        wanted: impl Fn(&Value) -> bool,
    ) -> Result<Option<Value>> {
        let reply = self
            .s
            .call(format!("oci {path}"), "GET", path.into())
            .host(host)
            .send()
            .await?;
        let list = reply.json();
        Ok(list
            .as_array()
            .and_then(|l| l.iter().find(|v| wanted(v)))
            .cloned())
    }

    async fn identity(&self, kind: &str, name: &str, extra: Value) -> Result<Reply> {
        let mut body = json!({"compartmentId": self.tenancy, "name": name,
                              "description": "Seeded"});
        for (k, v) in extra.as_object().into_iter().flatten() {
            body[k] = v.clone();
        }
        self.post(&self.host("identity"), &format!("/20160918/{kind}"), body)
            .await
    }

    async fn group(&self, name: &str) -> Result<String> {
        let path = format!(
            "/20160918/groups?compartmentId={}&name={}",
            self.tenancy,
            encode(name)
        );
        let found = self
            .find(&self.host("identity"), &path, |g| g["name"] == name)
            .await?;
        found
            .and_then(|g| g["id"].as_str().map(str::to_string))
            .with_context(|| format!("no oci group is named `{name}`"))
    }

    async fn buckets(&self, buckets: &[Bucket]) -> Result<()> {
        if buckets.is_empty() {
            return Ok(());
        }
        let host = self.host("objectstorage");
        let namespace = self.s.env("oci", "OCI_NAMESPACE").await?;
        for b in buckets {
            let body = json!({"compartmentId": self.compartment, "name": b.name});
            self.post(&host, &format!("/n/{namespace}/b/"), body)
                .await?;
            for o in &b.objects {
                self.s
                    .call(
                        format!("oci object `{}/{}`", b.name, o.key),
                        "PUT",
                        format!("/n/{namespace}/b/{}/o/{}", b.name, encode_key(&o.key)),
                    )
                    .host(&host)
                    .bytes("application/octet-stream", o.data(&self.s.files)?)
                    .send()
                    .await?;
            }
        }
        Ok(())
    }

    /// The vault and its key are created with the first secret that needs them.
    async fn secret(&self, x: &Secret) -> Result<()> {
        let usable = |v: &Value| v["displayName"] == *x.vault && v["lifecycleState"] == "ACTIVE";
        let kms = self.host("kms");
        let list = format!("/20180608/vaults?compartmentId={}", self.compartment);
        let vault = match self.find(&kms, &list, usable).await? {
            Some(v) => v,
            None => {
                let body = json!({"compartmentId": self.compartment, "displayName": x.vault,
                                  "vaultType": "DEFAULT"});
                self.post(&kms, "/20180608/vaults", body).await?.json()
            }
        };
        let keys = vault["managementEndpoint"]
            .as_str()
            .and_then(|e| e.strip_prefix("https://"))
            .context("the vault has no management endpoint")?;
        let list = format!("/20180608/keys?compartmentId={}", self.compartment);
        let key = match self.find(keys, &list, usable).await? {
            Some(k) => k,
            None => {
                let body = json!({"compartmentId": self.compartment, "displayName": x.vault,
                                  "keyShape": {"algorithm": "AES", "length": 32}});
                self.post(keys, "/20180608/keys", body).await?.json()
            }
        };
        let body = json!({"compartmentId": self.compartment, "secretName": x.name,
                          "vaultId": vault["id"], "keyId": key["id"],
                          "secretContent": {"contentType": "BASE64",
                                            "content": B64.encode(&x.value)}});
        self.post(&self.new_host("vaults"), "/20180608/secrets", body)
            .await
            .map(drop)
    }

    async fn function(&self, f: &Function) -> Result<()> {
        let host = self.new_host("functions");
        let list = format!("/20181201/applications?compartmentId={}", self.compartment);
        let named = |a: &Value| a["displayName"] == *f.application;
        let app = match self.find(&host, &list, named).await? {
            Some(a) => a,
            None => {
                let body = json!({"compartmentId": self.compartment, "subnetIds": [],
                                  "displayName": f.application});
                self.post(&host, "/20181201/applications", body)
                    .await?
                    .json()
            }
        };
        let mut config = f.environment.clone();
        config.insert("MCLE_RUNTIME".into(), f.runtime.clone());
        config.insert("MCLE_HANDLER".into(), f.handler.clone());
        let code = B64.encode(self.s.files.code(&f.code)?);
        let body = json!({"applicationId": app["id"], "displayName": f.name,
                          "memoryInMBs": f.memory, "config": config,
                          "image": format!("data:application/zip;base64,{code}")});
        self.post(&host, "/20181201/functions", body)
            .await
            .map(drop)
    }
}
