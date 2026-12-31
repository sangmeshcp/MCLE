use super::{encode, encode_key, fields, named, or_empty, Object, Seeder};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const ARM: &str = "management.azure.com";
/// Key Vault answers only requests that carry a token, whoever it is for.
const TOKEN: &str = "Bearer e30.eyJvaWQiOiJtY2xlLXNlZWQifQ.";

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Seed {
    location: Option<String>,
    /// Holds everything below.
    resource_group: Option<String>,
    #[serde(deserialize_with = "or_empty")]
    resource_groups: Vec<String>,
    #[serde(deserialize_with = "named")]
    storage_accounts: Vec<StorageAccount>,
    #[serde(deserialize_with = "named")]
    key_vaults: Vec<KeyVault>,
    #[serde(deserialize_with = "named")]
    service_buses: Vec<ServiceBus>,
    #[serde(deserialize_with = "or_empty")]
    identities: Vec<String>,
    #[serde(deserialize_with = "or_empty")]
    role_assignments: Vec<RoleAssignment>,
    #[serde(deserialize_with = "or_empty")]
    functions: Vec<Function>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageAccount {
    name: String,
    #[serde(default, deserialize_with = "named")]
    containers: Vec<Container>,
    #[serde(default, deserialize_with = "or_empty")]
    queues: Vec<String>,
    #[serde(default, deserialize_with = "or_empty")]
    tables: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Container {
    name: String,
    #[serde(default, deserialize_with = "or_empty")]
    objects: Vec<Object>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyVault {
    name: String,
    #[serde(default, deserialize_with = "or_empty")]
    secrets: Vec<super::Secret>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceBus {
    name: String,
    #[serde(default, deserialize_with = "or_empty")]
    queues: Vec<String>,
    #[serde(default, deserialize_with = "named")]
    topics: Vec<Topic>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Topic {
    name: String,
    #[serde(default, deserialize_with = "or_empty")]
    subscriptions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleAssignment {
    /// A role's display name.
    role: String,
    /// A managed identity in the resource group, or else `principal_id`.
    identity: Option<String>,
    principal_id: Option<String>,
    /// A resource ID; the resource group by default.
    scope: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Function {
    name: String,
    /// `FUNCTIONS_WORKER_RUNTIME`: `python` or `node`.
    runtime: String,
    code: String,
    #[serde(default, deserialize_with = "fields")]
    environment: BTreeMap<String, String>,
}

struct Azure<'a> {
    s: &'a Seeder<'a>,
    location: String,
    subscription: String,
    tenant: String,
    group: String,
}

impl Seed {
    pub fn objects(&self) -> impl Iterator<Item = &Object> {
        (self.storage_accounts.iter())
            .flat_map(|a| &a.containers)
            .flat_map(|c| &c.objects)
    }

    pub fn sources(&self) -> impl Iterator<Item = &str> {
        self.functions.iter().map(|f| f.code.as_str())
    }

    fn uses_group(&self) -> bool {
        self.resource_group.is_some()
            || !(self.storage_accounts.is_empty()
                && self.key_vaults.is_empty()
                && self.service_buses.is_empty()
                && self.identities.is_empty()
                && self.role_assignments.is_empty()
                && self.functions.is_empty())
    }

    pub async fn apply(&self, s: &Seeder<'_>) -> Result<()> {
        if self.resource_groups.is_empty() && !self.uses_group() {
            return Ok(());
        }
        let subscription = s.env("azure", "AZURE_SUBSCRIPTION_ID").await?;
        let group = self.resource_group.as_deref().unwrap_or("mcle-seed");
        let az = Azure {
            s,
            location: self.location.clone().unwrap_or_else(|| "eastus".into()),
            tenant: s.env("azure", "AZURE_TENANT_ID").await?,
            group: format!("/subscriptions/{subscription}/resourceGroups/{group}"),
            subscription,
        };
        let own = self.uses_group().then_some(group);
        for g in self.resource_groups.iter().map(String::as_str).chain(own) {
            let id = format!("/subscriptions/{}/resourceGroups/{g}", az.subscription);
            az.put(&id, "2021-04-01", json!({"location": az.location}))
                .await?;
        }
        for a in &self.storage_accounts {
            az.storage(a).await?;
        }
        for v in &self.key_vaults {
            az.vault(v).await?;
        }
        for b in &self.service_buses {
            az.service_bus(b).await?;
        }
        for i in &self.identities {
            az.put(
                &az.identity(i),
                "2023-01-31",
                json!({"location": az.location}),
            )
            .await?;
        }
        for f in &self.functions {
            az.function(f).await?;
        }
        for r in &self.role_assignments {
            az.assign(r).await?;
        }
        Ok(())
    }
}

impl Azure<'_> {
    async fn put(&self, id: &str, version: &str, body: Value) -> Result<Value> {
        let path = format!("{id}?api-version={version}");
        self.s
            .call(format!("azure `{id}`"), "PUT", path)
            .host(ARM)
            .header("authorization", TOKEN)
            .json(&body)
            .send()
            .await
            .map(|r| r.json())
    }

    async fn get(&self, id: &str, query: &str) -> Result<Value> {
        self.s
            .call(format!("azure `{id}`"), "GET", format!("{id}?{query}"))
            .host(ARM)
            .header("authorization", TOKEN)
            .send()
            .await
            .map(|r| r.json())
    }

    fn identity(&self, name: &str) -> String {
        format!(
            "{}/providers/Microsoft.ManagedIdentity/userAssignedIdentities/{name}",
            self.group
        )
    }

    async fn storage(&self, a: &StorageAccount) -> Result<()> {
        const VERSION: &str = "2023-01-01";
        let id = format!(
            "{}/providers/Microsoft.Storage/storageAccounts/{}",
            self.group, a.name
        );
        let body = json!({"location": self.location, "sku": {"name": "Standard_LRS"},
                          "kind": "StorageV2"});
        self.put(&id, VERSION, body).await?;
        for c in &a.containers {
            let container = format!("{id}/blobServices/default/containers/{}", c.name);
            self.put(&container, VERSION, json!({})).await?;
            for o in &c.objects {
                self.s
                    .call(
                        format!("azure blob `{}/{}/{}`", a.name, c.name, o.key),
                        "PUT",
                        format!("/{}/{}", c.name, encode_key(&o.key)),
                    )
                    .host(&format!("{}.blob.core.windows.net", a.name))
                    .header("x-ms-blob-type", "BlockBlob")
                    .header("x-ms-version", "2021-08-06")
                    .bytes("application/octet-stream", o.data(&self.s.files)?)
                    .send()
                    .await?;
            }
        }
        for q in &a.queues {
            let queue = format!("{id}/queueServices/default/queues/{q}");
            self.put(&queue, VERSION, json!({})).await?;
        }
        for t in &a.tables {
            let table = format!("{id}/tableServices/default/tables/{t}");
            self.put(&table, VERSION, json!({})).await?;
        }
        Ok(())
    }

    async fn vault(&self, v: &KeyVault) -> Result<()> {
        let id = format!(
            "{}/providers/Microsoft.KeyVault/vaults/{}",
            self.group, v.name
        );
        let body = json!({"location": self.location, "properties": {
            "tenantId": self.tenant, "sku": {"family": "A", "name": "standard"},
            "accessPolicies": [], "enableRbacAuthorization": true}});
        self.put(&id, "2023-07-01", body).await?;
        for x in &v.secrets {
            self.s
                .call(
                    format!("azure secret `{}/{}`", v.name, x.name),
                    "PUT",
                    format!("/secrets/{}?api-version=7.4", encode(&x.name)),
                )
                .host(&format!("{}.vault.azure.net", v.name))
                .header("authorization", TOKEN)
                .json(&json!({"value": x.value}))
                .send()
                .await?;
        }
        Ok(())
    }

    async fn service_bus(&self, b: &ServiceBus) -> Result<()> {
        const VERSION: &str = "2021-11-01";
        let id = format!(
            "{}/providers/Microsoft.ServiceBus/namespaces/{}",
            self.group, b.name
        );
        let body = json!({"location": self.location, "sku": {"name": "Standard"}});
        self.put(&id, VERSION, body).await?;
        let empty = || json!({"properties": {}});
        for q in &b.queues {
            self.put(&format!("{id}/queues/{q}"), VERSION, empty())
                .await?;
        }
        for t in &b.topics {
            let topic = format!("{id}/topics/{}", t.name);
            self.put(&topic, VERSION, empty()).await?;
            for x in &t.subscriptions {
                self.put(&format!("{topic}/subscriptions/{x}"), VERSION, empty())
                    .await?;
            }
        }
        Ok(())
    }

    async fn function(&self, f: &Function) -> Result<()> {
        let id = format!("{}/providers/Microsoft.Web/sites/{}", self.group, f.name);
        let settings: Vec<Value> = (f.environment.iter())
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain([("FUNCTIONS_WORKER_RUNTIME", f.runtime.as_str())])
            .map(|(k, v)| json!({"name": k, "value": v}))
            .collect();
        let body = json!({"location": self.location, "kind": "functionapp,linux",
                          "properties": {"siteConfig": {"appSettings": settings}}});
        self.put(&id, "2023-12-01", body).await?;
        self.s
            .call(
                format!("azure function `{}`", f.name),
                "POST",
                "/api/zipdeploy".into(),
            )
            .host(&format!("{}.scm.azurewebsites.net", f.name))
            .header("authorization", TOKEN)
            .bytes("application/zip", self.s.files.code(&f.code)?)
            .send()
            .await
            .map(drop)
    }

    async fn assign(&self, r: &RoleAssignment) -> Result<()> {
        let principal = match (&r.identity, &r.principal_id) {
            (Some(name), None) => {
                let id = self
                    .get(&self.identity(name), "api-version=2023-01-31")
                    .await?;
                let principal = id["properties"]["principalId"].as_str();
                principal
                    .with_context(|| format!("identity `{name}` has no principal"))?
                    .to_string()
            }
            (None, Some(id)) => id.clone(),
            _ => bail!("a role assignment takes one of `identity` and `principal_id`"),
        };
        let filter = encode(&format!("roleName eq '{}'", r.role.replace('\'', "''")));
        let roles = self
            .get(
                &format!(
                    "/subscriptions/{}/providers/Microsoft.Authorization/roleDefinitions",
                    self.subscription
                ),
                &format!("api-version=2022-04-01&$filter={filter}"),
            )
            .await?;
        let role = roles["value"][0]["id"]
            .as_str()
            .with_context(|| format!("no azure role is named `{}`", r.role))?;
        let scope = r.scope.as_deref().unwrap_or(&self.group);
        // The same grant always has the same name, so seeding again changes nothing.
        let name = uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!("{scope}|{role}|{principal}").as_bytes(),
        );
        let id = format!("{scope}/providers/Microsoft.Authorization/roleAssignments/{name}");
        let body = json!({"properties": {"roleDefinitionId": role, "principalId": principal,
                                         "principalType": "ServicePrincipal"}});
        self.put(&id, "2022-04-01", body).await.map(drop)
    }
}
