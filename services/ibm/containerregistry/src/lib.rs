#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod account;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_engine_registry::{Image, RegistryEngine, RegistryError};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static NAMESPACE: Kind = Kind::new("icr.namespace", "Namespace");

/// Registry hosts and the region each serves.
const REGISTRIES: [(&str, &str); 8] = [
    ("us", "us-south"),
    ("uk", "eu-gb"),
    ("de", "eu-de"),
    ("jp", "jp-tok"),
    ("jp2", "jp-osa"),
    ("au", "au-syd"),
    ("br", "br-sao"),
    ("ca", "ca-tor"),
];

/// Namespaces, and the images pushed to them through the registry as `<namespace>/<repo>`.
pub struct ContainerRegistry {
    records: Records,
    images: RegistryEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ContainerRegistry {
        records: Records::new(host),
        images: RegistryEngine::new(host),
    })
}

fn reg(e: RegistryError) -> CloudError {
    match e {
        RegistryError::NameUnknown | RegistryError::ManifestUnknown => {
            not_found("Image", &e.message()).with_code("CRG0009E")
        }
        _ => records::invalid(e.message()),
    }
}

/// The registry host images of a registry label are named under.
fn image_host(reg: &str) -> String {
    if reg == "global" {
        "icr.io".into()
    } else {
        format!("{reg}.icr.io")
    }
}

/// `(repository, tag or digest)` of an image reference such as `us.icr.io/ns/app:1`; the
/// reference is `latest` when it names neither.
fn reference(image: &str) -> (String, String) {
    let path = match image.split_once('/') {
        Some((h, rest)) if h.contains('.') || h.contains(':') || h == "localhost" => rest,
        _ => image,
    };
    if let Some((repo, digest)) = path.split_once('@') {
        return (repo.into(), digest.into());
    }
    match path.rsplit_once(':') {
        Some((repo, tag)) if !tag.contains('/') => (repo.into(), tag.into()),
        _ => (path.into(), "latest".into()),
    }
}

fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn valid(name: &str) -> bool {
    (4..=30).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// `(registry label, region)` of a request: `us.icr.io` is `("us", "us-south")`; the global
/// registry `icr.io` is `("global", "global")`.
fn registry(input: &OpInput) -> (String, String) {
    let host = header(input, "host").unwrap_or_default();
    let label = host
        .strip_suffix(".icr.io")
        .and_then(|h| h.rsplit('.').next());
    match label.and_then(|l| REGISTRIES.iter().find(|r| r.0 == l)) {
        Some((l, region)) => ((*l).into(), (*region).into()),
        None => ("global".into(), "global".into()),
    }
}

fn reg_err(image: &str) -> impl Fn(RegistryError) -> CloudError + '_ {
    move |e| match e {
        RegistryError::NameUnknown | RegistryError::ManifestUnknown => {
            not_found("Image", image).with_code("CRG0009E")
        }
        e => reg(e),
    }
}

impl ContainerRegistry {
    fn mine(&self, ctx: &RequestContext, reg: &str) -> Vec<Value> {
        let (account, _, _) = records::scope(ctx);
        self.records
            .all(ctx, &NAMESPACE)
            .into_iter()
            .filter(|n| n["_registry"] == reg && n["account"] == account.as_str())
            .collect()
    }

    /// Every image in the account's namespaces of this registry, by repository.
    fn all_images(&self, ctx: &RequestContext, reg: &str) -> Vec<(String, Image)> {
        let namespaces: Vec<String> = self
            .mine(ctx, reg)
            .iter()
            .filter_map(|n| n["name"].as_str().map(str::to_string))
            .collect();
        self.images
            .repositories(&ctx.sandbox, None, None)
            .into_iter()
            .filter(|r| {
                r.split_once('/')
                    .is_some_and(|(ns, _)| namespaces.iter().any(|n| n == ns))
            })
            .flat_map(|r| {
                self.images
                    .images(&ctx.sandbox, &r)
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |i| (r.clone(), i))
            })
            .collect()
    }

    /// The repository and digest an image reference names, in one of the account's namespaces.
    fn resolve(
        &self,
        ctx: &RequestContext,
        reg: &str,
        image: &str,
    ) -> Result<(String, String), CloudError> {
        let (repo, r) = reference(image);
        let ns = repo.split('/').next().unwrap_or_default();
        if !self.mine(ctx, reg).iter().any(|n| n["name"] == ns) {
            return Err(not_found("Namespace", ns).with_code("CRG0011E"));
        }
        let (digest, _) = self
            .images
            .manifest(&ctx.sandbox, &repo, &r)
            .map_err(reg_err(image))?;
        Ok((repo, digest))
    }

    fn images_op(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        op: &str,
        reg: &str,
    ) -> Result<OpOutput, CloudError> {
        let host = image_host(reg);
        let sb = &ctx.sandbox;
        let many = |k: &str| -> Vec<&str> {
            input
                .query
                .iter()
                .filter(|(q, _)| q == k)
                .map(|(_, v)| v.as_str())
                .collect()
        };
        let image = input.param("image").unwrap_or_default();
        match op {
            "list_images" => {
                let (namespaces, repos) = (many("namespace"), many("repository"));
                let out: Vec<Value> = self
                    .all_images(ctx, reg)
                    .into_iter()
                    .filter(|(r, i)| {
                        !i.tags.is_empty()
                            && (namespaces.is_empty()
                                || namespaces.iter().any(|n| r.starts_with(&format!("{n}/"))))
                            && (repos.is_empty()
                                || repos.iter().any(|x| reference(x).0 == *r))
                    })
                    .map(|(r, i)| {
                        json!({
                            "Id": i.digest,
                            "Created": i.pushed.unix_timestamp(),
                            "DigestTags": {&i.digest: i.tags},
                            "RepoTags": i.tags.iter().map(|t| format!("{host}/{r}:{t}")).collect::<Vec<_>>(),
                            "RepoDigests": [format!("{host}/{r}@{}", i.digest)],
                            "ManifestType": i.media_type,
                            "Size": i.size, "VirtualSize": i.size,
                            "Labels": {}, "ParentId": "",
                            "ConfigurationIssueCount": 0, "ExemptIssueCount": 0, "IssueCount": 0,
                            "VulnerabilityCount": 0, "Vulnerable": "UNSCANNED",
                        })
                    })
                    .collect();
                Ok(OpOutput::json(json!(out)))
            }
            "list_image_digests" => {
                let b = &input.body;
                let repos: Vec<String> = b["repositories"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|r| r.as_str())
                            .map(|r| reference(r).0)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut by_digest: Vec<Value> = Vec::new();
                for (r, i) in self.all_images(ctx, reg) {
                    if b["exclude_tagged"] == true && !i.tags.is_empty() {
                        continue;
                    }
                    if !repos.is_empty() && !repos.contains(&r) {
                        continue;
                    }
                    let tags: serde_json::Map<String, Value> =
                        i.tags.iter().map(|t| (t.clone(), json!({}))).collect();
                    let at = match by_digest.iter().position(|d| d["id"] == i.digest.as_str()) {
                        Some(n) => n,
                        None => {
                            by_digest.push(json!({"id": i.digest, "created": i.pushed.unix_timestamp(), "manifestType": i.media_type, "size": i.size, "repoTags": {}}));
                            by_digest.len() - 1
                        }
                    };
                    by_digest[at]["repoTags"][format!("{host}/{r}")] = Value::Object(tags);
                }
                Ok(OpOutput::json(json!(by_digest)))
            }
            "tag_image" => {
                let from = input.query("fromimage").unwrap_or_default();
                let to = input.query("toimage").unwrap_or_default();
                let (src, digest) = self.resolve(ctx, reg, from)?;
                let (dst, tag) = reference(to);
                if tag.starts_with("sha256:") {
                    return Err(records::invalid("The target image must name a tag"));
                }
                let ns = dst.split('/').next().unwrap_or_default();
                if !self.mine(ctx, reg).iter().any(|n| n["name"] == ns) {
                    return Err(not_found("Namespace", ns).with_code("CRG0011E"));
                }
                if src != dst {
                    let (_, m) = self
                        .images
                        .manifest(sb, &src, &digest)
                        .map_err(reg_err(from))?;
                    self.images
                        .put_manifest(sb, &dst, &digest, Some(&m.media_type), m.data)
                        .map_err(reg_err(to))?;
                }
                self.images
                    .set_tag(sb, &dst, &tag, &digest)
                    .map_err(reg_err(to))?;
                Ok(OpOutput::empty(201))
            }
            "delete_image" => {
                let (repo, digest) = self.resolve(ctx, reg, image)?;
                self.images
                    .delete_manifest(sb, &repo, &digest)
                    .map_err(reg_err(image))?;
                Ok(OpOutput::json(
                    json!({"Untagged": format!("{host}/{repo}@{digest}")}),
                ))
            }
            "delete_image_tag" => {
                let (repo, tag) = reference(image);
                self.resolve(ctx, reg, image)?;
                self.images
                    .delete_manifest(sb, &repo, &tag)
                    .map_err(reg_err(image))?;
                Ok(OpOutput::json(
                    json!({"Untagged": format!("{host}/{repo}:{tag}")}),
                ))
            }
            "inspect_image" | "get_image_manifest" => {
                let (repo, digest) = self.resolve(ctx, reg, image)?;
                let (_, m) = self
                    .images
                    .manifest(sb, &repo, &digest)
                    .map_err(reg_err(image))?;
                let doc: Value = serde_json::from_slice(&m.data).unwrap_or(Value::Null);
                if op == "get_image_manifest" {
                    return Ok(OpOutput::json(doc));
                }
                let config: Value = doc["config"]["digest"]
                    .as_str()
                    .and_then(|d| self.images.blob(sb, d))
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or(Value::Null);
                let size: u64 = doc["layers"]
                    .as_array()
                    .map(|ls| ls.iter().filter_map(|l| l["size"].as_u64()).sum())
                    .unwrap_or(0);
                let pushed = self
                    .images
                    .images(sb, &repo)
                    .unwrap_or_default()
                    .into_iter()
                    .find(|i| i.digest == digest)
                    .map(|i| i.pushed.unix_timestamp())
                    .unwrap_or_default();
                let s = |k: &str| config[k].as_str().unwrap_or_default().to_string();
                Ok(OpOutput::json(json!({
                    "Id": doc["config"]["digest"].as_str().unwrap_or(&digest),
                    "Created": config["created"].as_str().map(str::to_string).unwrap_or_else(|| pushed.to_string()),
                    "Architecture": s("architecture"), "Os": s("os"), "OsVersion": s("os.version"),
                    "Author": s("author"), "Comment": s("comment"), "Container": s("container"),
                    "DockerVersion": s("docker_version"), "Parent": s("parent"),
                    "Config": config.get("config").cloned().unwrap_or(json!({})),
                    "ContainerConfig": config.get("container_config").cloned().unwrap_or(json!({})),
                    "RootFS": config.get("rootfs").cloned().unwrap_or(json!({"type": "layers", "layers": []})),
                    "ManifestType": m.media_type,
                    "Size": size, "VirtualSize": size,
                })))
            }
            _ => Err(CloudError::not_implemented("containerregistry", op)),
        }
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        op: &str,
    ) -> Result<OpOutput, CloudError> {
        let (reg, region) = registry(input);
        if matches!(
            op,
            "set_retention_policy"
                | "get_retention_policy"
                | "list_retention_policies"
                | "get_quota"
                | "update_quota"
                | "get_settings"
                | "update_settings"
                | "get_plans"
                | "update_plans"
        ) {
            return self.account_op(ctx, input, op, &reg);
        }
        if op.contains("image") {
            return self.images_op(ctx, input, op, &reg);
        }
        let name = input.param("name").unwrap_or_default().to_string();
        let key = format!("{reg}/{name}");
        let view = |n: &Value| {
            let mut n = n.clone();
            if let Some(m) = n.as_object_mut() {
                m.retain(|k, _| !k.starts_with('_'));
            }
            n
        };
        match op {
            "list_namespaces" => Ok(OpOutput::json(json!(self
                .mine(ctx, &reg)
                .iter()
                .map(|n| n["name"].clone())
                .collect::<Vec<_>>()))),
            "list_namespace_details" => Ok(OpOutput::json(json!(self
                .mine(ctx, &reg)
                .iter()
                .map(view)
                .collect::<Vec<_>>()))),
            "create_namespace" => {
                if !valid(&name) {
                    return Err(records::invalid(
                        "Namespace names are 4-30 lowercase letters, digits, - or _",
                    )
                    .with_code("CRG0002E"));
                }
                let (account, rg, _) = records::scope(ctx);
                if let Some(n) = self.records.find(ctx, &NAMESPACE, &key) {
                    return if n["account"] == account.as_str() {
                        Ok(OpOutput::json(json!({"namespace": name, "crn": n["crn"]})))
                    } else {
                        Err(
                            conflict(format!("The namespace {name} is owned by another account"))
                                .with_code("CRG0004E"),
                        )
                    };
                }
                let now = self.records.now();
                let crn = records::crn(ctx, "container-registry", &region, "", "namespace", &name);
                let n = json!({
                    "name": name, "account": account, "crn": crn,
                    "resource_group": header(input, "x-auth-resource-group").unwrap_or(&rg),
                    "created_date": now, "updated_date": now, "resource_created_date": now,
                    "_registry": reg,
                });
                self.records.create(ctx, &NAMESPACE, &key, n)?;
                Ok(OpOutput::json_status(
                    201,
                    json!({"namespace": name, "crn": crn}),
                ))
            }
            "assign_namespace" => {
                let rg = header(input, "x-auth-resource-group")
                    .ok_or_else(|| records::invalid("X-Auth-Resource-Group is required"))?
                    .to_string();
                self.mine(ctx, &reg)
                    .iter()
                    .find(|n| n["name"] == name.as_str())
                    .ok_or_else(|| not_found("Namespace", &name))?;
                let now = self.records.now();
                let n = self.records.patch(ctx, &NAMESPACE, &key, &json!({"resource_group": rg, "updated_date": now, "resource_created_date": now}))?;
                Ok(OpOutput::json(json!({"namespace": name, "crn": n["crn"]})))
            }
            "delete_namespace" => {
                self.mine(ctx, &reg)
                    .iter()
                    .find(|n| n["name"] == name.as_str())
                    .ok_or_else(|| not_found("Namespace", &name))?;
                self.records.delete(ctx, &NAMESPACE, &key)?;
                let prefix = format!("{name}/");
                for r in self.images.repositories(&ctx.sandbox, None, None) {
                    if r.starts_with(&prefix) {
                        self.images.delete_repository(&ctx.sandbox, &r);
                    }
                }
                Ok(OpOutput::empty(204))
            }
            _ => Err(CloudError::not_implemented("containerregistry", op)),
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for ContainerRegistry {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.handle(ctx, &input, meta.name)
    }
}
