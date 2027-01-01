use super::{encode, encode_key, fields, named, or_empty, Object, Reply, Seeder};
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const RESOURCES: &str = "resource-controller.cloud.ibm.com";
const IAM: &str = "iam.cloud.ibm.com";
const COS_TARGET: &str =
    "crn:v1:bluemix:public:globalcatalog::::deployment:cloud-object-storage-standard-global";

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Seed {
    region: Option<String>,
    /// Name of the service instances and Code Engine project that hold the rest.
    instance: Option<String>,
    #[serde(deserialize_with = "named")]
    buckets: Vec<Bucket>,
    #[serde(deserialize_with = "or_empty")]
    secrets: Vec<super::Secret>,
    /// Event Streams topics.
    #[serde(deserialize_with = "named")]
    topics: Vec<Topic>,
    #[serde(deserialize_with = "or_empty")]
    service_ids: Vec<String>,
    #[serde(deserialize_with = "named")]
    access_groups: Vec<AccessGroup>,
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
struct Topic {
    name: String,
    #[serde(default = "one")]
    partitions: u32,
}

fn one() -> u32 {
    1
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessGroup {
    name: String,
    /// Service ID names, or IAM IDs.
    #[serde(default, deserialize_with = "or_empty")]
    members: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    service_id: Option<String>,
    access_group: Option<String>,
    roles: Vec<String>,
    /// The service's name, such as `cloud-object-storage`; every service by default.
    service: Option<String>,
    /// Further resource attributes, such as `resource: my-bucket`.
    #[serde(default, deserialize_with = "fields")]
    attributes: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Function {
    name: String,
    runtime: String,
    code: String,
    main: Option<String>,
    #[serde(default, deserialize_with = "fields")]
    environment: BTreeMap<String, String>,
}

struct Ibm<'a> {
    s: &'a Seeder<'a>,
    region: String,
    instance: String,
}

impl Seed {
    pub fn objects(&self) -> impl Iterator<Item = &Object> {
        self.buckets.iter().flat_map(|b| &b.objects)
    }

    pub fn sources(&self) -> impl Iterator<Item = &str> {
        self.functions.iter().map(|f| f.code.as_str())
    }

    pub async fn apply(&self, s: &Seeder<'_>) -> Result<()> {
        let ibm = Ibm {
            s,
            region: self.region.clone().unwrap_or_else(|| "us-south".into()),
            instance: self.instance.clone().unwrap_or_else(|| "mcle-seed".into()),
        };
        ibm.buckets(&self.buckets).await?;
        ibm.secrets(&self.secrets).await?;
        ibm.topics(&self.topics).await?;
        ibm.functions(&self.functions).await?;
        if self.service_ids.is_empty() && self.access_groups.is_empty() && self.policies.is_empty()
        {
            return Ok(());
        }
        let account = ibm
            .resource_group()
            .await?
            .string("/resources/0/account_id")?;
        for name in &self.service_ids {
            let body = json!({"account_id": account, "name": name});
            ibm.send("POST", IAM, "/v1/serviceids".into(), body).await?;
        }
        for g in &self.access_groups {
            let path = format!("/v2/groups?account_id={account}");
            let group = ibm
                .send("POST", IAM, path, json!({"name": g.name}))
                .await?
                .string("/id")?;
            let mut members = Vec::new();
            for m in &g.members {
                let id = ibm.iam_id(m, &account).await?;
                let kind = if id.starts_with("iam-") {
                    "service"
                } else {
                    "user"
                };
                members.push(json!({"iam_id": id, "type": kind}));
            }
            if !members.is_empty() {
                let path = format!("/v2/groups/{group}/members");
                ibm.send("PUT", IAM, path, json!({"members": members}))
                    .await?;
            }
        }
        for p in &self.policies {
            ibm.policy(p, &account).await?;
        }
        Ok(())
    }
}

impl Ibm<'_> {
    async fn send(&self, method: &str, host: &str, path: String, body: Value) -> Result<Reply> {
        let name = body["name"].as_str().unwrap_or_default();
        let call = self
            .s
            .call(format!("ibm {path} `{name}`"), method, path)
            .host(host);
        let call = if body.is_null() {
            call
        } else {
            call.json(&body)
        };
        call.send().await
    }

    async fn resource_group(&self) -> Result<Reply> {
        let path = "/v2/resource_groups?default=true";
        self.send("GET", RESOURCES, path.into(), Value::Null).await
    }

    /// The service's instance with the seed's name in `target`, created when there is none.
    async fn instance(&self, service: &str, plan: &str, target: &str) -> Result<Value> {
        let path = format!("/v2/resource_instances?name={}", encode(&self.instance));
        let list = self.send("GET", RESOURCES, path, Value::Null).await?.json();
        let found = list["resources"].as_array().and_then(|l| {
            l.iter()
                .filter(|i| i["resource_id"] == service && i["state"] == "active")
                .find(|i| target == COS_TARGET || i["region_id"] == target)
        });
        if let Some(i) = found {
            return Ok(i.clone());
        }
        let group = self.resource_group().await?.string("/resources/0/id")?;
        let body = json!({"name": self.instance, "target": target, "resource_group": group,
                          "resource_plan_id": plan});
        let path = "/v2/resource_instances".to_string();
        Ok(self.send("POST", RESOURCES, path, body).await?.json())
    }

    async fn buckets(&self, buckets: &[Bucket]) -> Result<()> {
        if buckets.is_empty() {
            return Ok(());
        }
        let cos = self
            .instance("cloud-object-storage", "standard", COS_TARGET)
            .await?;
        let id = cos["id"].as_str().context("no object storage instance")?;
        let host = format!("s3.{}.cloud-object-storage.appdomain.cloud", self.region);
        for b in buckets {
            self.s
                .call(
                    format!("ibm bucket `{}`", b.name),
                    "PUT",
                    format!("/{}", b.name),
                )
                .host(&host)
                .header("ibm-service-instance-id", id)
                .send()
                .await?;
            for o in &b.objects {
                self.s
                    .call(
                        format!("ibm object `{}/{}`", b.name, o.key),
                        "PUT",
                        format!("/{}/{}", b.name, encode_key(&o.key)),
                    )
                    .host(&host)
                    .bytes("application/octet-stream", o.data(&self.s.files)?)
                    .send()
                    .await?;
            }
        }
        Ok(())
    }

    async fn secrets(&self, secrets: &[super::Secret]) -> Result<()> {
        if secrets.is_empty() {
            return Ok(());
        }
        let sm = self
            .instance("secrets-manager", "secrets-manager-trial", &self.region)
            .await?;
        let guid = sm["guid"].as_str().context("no secrets manager instance")?;
        let host = format!("{guid}.{}.secrets-manager.appdomain.cloud", self.region);
        for x in secrets {
            let body = json!({"secret_type": "arbitrary", "name": x.name, "payload": x.value});
            self.send("POST", &host, "/api/v2/secrets".into(), body)
                .await?;
        }
        Ok(())
    }

    async fn topics(&self, topics: &[Topic]) -> Result<()> {
        if topics.is_empty() {
            return Ok(());
        }
        let es = self
            .instance("messagehub", "messagehub-standard", &self.region)
            .await?;
        let body = json!({"name": self.instance, "source": es["id"]});
        let key = self
            .send("POST", RESOURCES, "/v2/resource_keys".into(), body)
            .await?;
        let url = key.string("/credentials/kafka_admin_url")?;
        let host = url.strip_prefix("https://").unwrap_or(&url);
        for t in topics {
            let body = json!({"name": t.name, "partitions": t.partitions});
            self.send("POST", host, "/admin/topics".into(), body)
                .await?;
        }
        Ok(())
    }

    async fn functions(&self, functions: &[Function]) -> Result<()> {
        if functions.is_empty() {
            return Ok(());
        }
        let host = format!("api.{}.codeengine.cloud.ibm.com", self.region);
        let list = self
            .send("GET", &host, "/v2/projects?limit=100".into(), Value::Null)
            .await?
            .json();
        let found = list["projects"]
            .as_array()
            .and_then(|l| l.iter().find(|p| p["name"] == *self.instance))
            .and_then(|p| p["id"].as_str().map(str::to_string));
        let project = match found {
            Some(id) => id,
            None => self
                .send(
                    "POST",
                    &host,
                    "/v2/projects".into(),
                    json!({"name": self.instance}),
                )
                .await?
                .string("/id")?,
        };
        for f in functions {
            let code = B64.encode(self.s.files.code(&f.code)?);
            let env: Vec<Value> = (f.environment.iter())
                .map(|(k, v)| json!({"type": "literal", "name": k, "value": v}))
                .collect();
            let mut body = json!({
                "name": f.name, "runtime": f.runtime, "code_binary": true,
                "code_reference": format!("data:application/zip;base64,{code}"),
                "run_env_variables": env,
            });
            if let Some(main) = &f.main {
                body["code_main"] = json!(main);
            }
            let path = format!("/v2/projects/{project}/functions");
            self.send("POST", &host, path, body).await?;
        }
        Ok(())
    }

    async fn iam_id(&self, name: &str, account: &str) -> Result<String> {
        if name.starts_with("iam-") || name.starts_with("IBMid-") {
            return Ok(name.into());
        }
        let path = format!("/v1/serviceids?account_id={account}&name={}", encode(name));
        let list = self.send("GET", IAM, path, Value::Null).await?;
        list.string("/serviceids/0/iam_id")
            .with_context(|| format!("no ibm service ID is named `{name}`"))
    }

    async fn policy(&self, p: &Policy, account: &str) -> Result<()> {
        let subject = match (&p.service_id, &p.access_group) {
            (Some(s), None) => json!({"name": "iam_id", "value": self.iam_id(s, account).await?}),
            (None, Some(g)) => {
                let path = format!("/v2/groups?account_id={account}&search={}", encode(g));
                let list = self.send("GET", IAM, path, Value::Null).await?.json();
                let id = list["groups"]
                    .as_array()
                    .and_then(|l| l.iter().find(|x| x["name"] == **g))
                    .map(|x| x["id"].clone())
                    .with_context(|| format!("no ibm access group is named `{g}`"))?;
                json!({"name": "access_group_id", "value": id})
            }
            _ => bail!("an ibm policy takes one of `service_id` and `access_group`"),
        };
        let roles: Vec<Value> = p
            .roles
            .iter()
            .map(|r| json!({"role_id": role(r)}))
            .collect();
        let mut attributes = vec![json!({"name": "accountId", "value": account})];
        if let Some(s) = &p.service {
            attributes.push(json!({"name": "serviceName", "value": s}));
        }
        for (k, v) in &p.attributes {
            attributes.push(json!({"name": k, "value": v}));
        }
        let body = json!({"type": "access", "subjects": [{"attributes": [subject]}],
                          "roles": roles, "resources": [{"attributes": attributes}]});
        self.send("POST", IAM, "/v1/policies".into(), body)
            .await
            .map(drop)
    }
}

/// The CRN of a role given by its name: `Reader`, `Writer` and `Manager` belong to services.
fn role(name: &str) -> String {
    match name {
        n if n.starts_with("crn:") => n.into(),
        "Reader" | "Writer" | "Manager" => {
            format!("crn:v1:bluemix:public:iam::::serviceRole:{name}")
        }
        _ => format!("crn:v1:bluemix:public:iam::::role:{name}"),
    }
}
