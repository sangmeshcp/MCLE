#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{conflict, defaults, invalid, not_found, one, Kind, Ocids};
use mcle_cloud_oci::DEFAULT_NAMESPACE;
use mcle_engine_registry::{Image, RegistryEngine, RegistryError};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

static KINDS: [Kind; 1] = [Kind::new(
    "ContainerRepository",
    "ContainerRepositories",
    "repositoryId",
    "containerrepo",
    "AVAILABLE",
)];

/// Container Registry repositories, and the images pushed to them through the registry as
/// `<namespace>/<repository display name>`.
pub struct Artifacts {
    ocids: Ocids,
    images: RegistryEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Artifacts {
        ocids: Ocids::new(host),
        images: RegistryEngine::new(host),
    })
}

fn time(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<String> {
    let bytes: Option<Vec<u8>> = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

fn registry_path(repo: &Value) -> String {
    format!(
        "{}/{}",
        repo["namespace"].as_str().unwrap_or(DEFAULT_NAMESPACE),
        repo["displayName"].as_str().unwrap_or_default()
    )
}

fn reg(e: RegistryError) -> CloudError {
    match e {
        RegistryError::NameUnknown | RegistryError::ManifestUnknown => {
            not_found("ContainerImage", &e.message())
        }
        _ => invalid(e.message()),
    }
}

/// An image: one manifest of one repository.
struct Pushed {
    repo: Value,
    image: Image,
}

fn fill(_kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    defaults(
        b,
        json!({"isPublic": false, "isImmutable": false, "readme": null, "imageCount": 0, "layerCount": 0, "layersSizeInBytes": 0, "billableSizeInGBs": 0, "namespace": DEFAULT_NAMESPACE}),
    );
    Ok(())
}

impl Artifacts {
    fn image_id(ctx: &RequestContext, repo: &Value, digest: &str) -> String {
        let key = format!("{}@{digest}", repo["id"].as_str().unwrap_or_default());
        format!(
            "ocid1.containerimage.oc1.{}.{}",
            Ocids::region(ctx),
            hex(&key)
        )
    }

    fn pushed(&self, ctx: &RequestContext, repo: &Value) -> Vec<Pushed> {
        self.images
            .images(&ctx.sandbox, &registry_path(repo))
            .unwrap_or_default()
            .into_iter()
            .map(|image| Pushed {
                repo: repo.clone(),
                image,
            })
            .collect()
    }

    fn find(&self, ctx: &RequestContext, id: &str) -> Result<Pushed, CloudError> {
        let missing = || not_found("ContainerImage", id);
        let key = id.rsplit('.').next().and_then(unhex).ok_or_else(missing)?;
        let (repo_id, digest) = key.split_once('@').ok_or_else(missing)?;
        let repo = self
            .ocids
            .get(ctx, &KINDS[0], repo_id)
            .map_err(|_| missing())?;
        self.pushed(ctx, &repo)
            .into_iter()
            .find(|p| p.image.digest == digest)
            .ok_or_else(missing)
    }

    fn layers(&self, ctx: &RequestContext, p: &Pushed) -> Vec<Value> {
        let doc = self
            .images
            .manifest(&ctx.sandbox, &registry_path(&p.repo), &p.image.digest)
            .ok()
            .and_then(|(_, m)| serde_json::from_slice::<Value>(&m.data).ok())
            .unwrap_or(Value::Null);
        doc["layers"]
            .as_array()
            .map(|ls| {
                ls.iter()
                    .map(|l| json!({"digest": l["digest"], "sizeInBytes": l["size"], "timeCreated": time(p.image.pushed)}))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn summary(ctx: &RequestContext, p: &Pushed) -> Value {
        let name = p.repo["displayName"].as_str().unwrap_or_default();
        let version = p.image.tags.first().cloned();
        json!({
            "id": Self::image_id(ctx, &p.repo, &p.image.digest),
            "compartmentId": p.repo["compartmentId"],
            "repositoryId": p.repo["id"],
            "repositoryName": name,
            "digest": p.image.digest,
            "displayName": match &version {
                Some(v) => format!("{name}:{v}"),
                None => format!("{name}@{}", p.image.digest),
            },
            "version": version,
            "lifecycleState": "AVAILABLE",
            "timeCreated": time(p.image.pushed),
            "freeformTags": {}, "definedTags": {}, "systemTags": {},
        })
    }

    fn image(&self, ctx: &RequestContext, p: &Pushed) -> Value {
        let mut v = Self::summary(ctx, p);
        let layers = self.layers(ctx, p);
        v["layersSizeInBytes"] = json!(layers
            .iter()
            .filter_map(|l| l["sizeInBytes"].as_u64())
            .sum::<u64>());
        v["layers"] = json!(layers);
        v["manifestSizeInBytes"] = json!(p.image.size);
        v["pullCount"] = json!(0);
        v["createdBy"] = json!(ctx.principal.id.clone());
        v["versions"] = json!(p
            .image
            .tags
            .iter()
            .map(|t| json!({"version": t, "createdBy": ctx.principal.id.clone(), "timeCreated": time(p.image.pushed)}))
            .collect::<Vec<_>>());
        v
    }

    /// A repository with the counts of what has been pushed to it.
    fn counted(&self, ctx: &RequestContext, mut repo: Value) -> Value {
        let pushed = self.pushed(ctx, &repo);
        let layers: Vec<Value> = pushed.iter().flat_map(|p| self.layers(ctx, p)).collect();
        let bytes: u64 = layers
            .iter()
            .filter_map(|l| l["sizeInBytes"].as_u64())
            .sum();
        repo["imageCount"] = json!(pushed.len());
        repo["layerCount"] = json!(layers.len());
        repo["layersSizeInBytes"] = json!(bytes);
        repo["billableSizeInGBs"] = json!(bytes.div_ceil(1 << 30));
        if let Some(p) = pushed.first() {
            repo["timeLastPushed"] = json!(time(p.image.pushed));
        }
        repo
    }

    fn images_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        match op {
            "ListContainerImages" => {
                let compartment = input.query("compartmentId");
                let q = |k: &str| input.query(k);
                let mut items: Vec<Value> = self
                    .ocids
                    .all(ctx, &KINDS[0], compartment)
                    .iter()
                    .filter(|r| q("repositoryId").is_none_or(|v| r["id"] == v))
                    .filter(|r| q("repositoryName").is_none_or(|v| r["displayName"] == v))
                    .flat_map(|r| self.pushed(ctx, r))
                    .map(|p| Self::summary(ctx, &p))
                    .filter(|i| {
                        ["displayName", "version", "lifecycleState"]
                            .iter()
                            .all(|k| q(k).is_none_or(|v| i[*k] == v))
                            && q("imageDigest").is_none_or(|v| i["digest"] == v)
                            && q("imageId").is_none_or(|v| i["id"] == v)
                            && q("isVersioned")
                                .is_none_or(|v| (v == "true") == i["version"].is_string())
                    })
                    .collect();
                let key = if q("sortBy") == Some("DISPLAYNAME") {
                    "displayName"
                } else {
                    "timeCreated"
                };
                items.sort_by(|a, b| a[key].as_str().cmp(&b[key].as_str()));
                if q("sortOrder") != Some("ASC") {
                    items.reverse();
                }
                Ok(OpOutput::json(
                    json!({"items": items, "remainingItemsCount": 0}),
                ))
            }
            "GetContainerImage" => {
                let p = self.find(ctx, input.param("imageId").unwrap_or_default())?;
                Ok(one(self.image(ctx, &p)))
            }
            "DeleteContainerImage" => {
                let p = self.find(ctx, input.param("imageId").unwrap_or_default())?;
                self.images
                    .delete_manifest(sb, &registry_path(&p.repo), &p.image.digest)
                    .map_err(reg)?;
                Ok(OpOutput::empty(204))
            }
            "RemoveContainerVersion" => {
                let p = self.find(ctx, input.param("imageId").unwrap_or_default())?;
                let version = input.body["version"].as_str().unwrap_or_default();
                if !p.image.tags.iter().any(|t| t == version) {
                    return Err(not_found("ContainerImageVersion", version));
                }
                if p.repo["isImmutable"] == true {
                    return Err(conflict("The repository is immutable"));
                }
                self.images
                    .delete_manifest(sb, &registry_path(&p.repo), version)
                    .map_err(reg)?;
                let p = self.find(ctx, input.param("imageId").unwrap_or_default())?;
                Ok(one(self.image(ctx, &p)))
            }
            _ => Err(CloudError::not_implemented("artifacts", op)),
        }
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return out;
        }
        if op == "CreateContainerRepository" {
            self.ocids.refuse_duplicate(
                ctx,
                &KINDS[0],
                &input.body,
                "displayName",
                "compartmentId",
            )?;
        }
        if op.contains("ContainerImage") || op == "RemoveContainerVersion" {
            return self.images_op(ctx, op, input);
        }
        let repo = match op {
            "DeleteContainerRepository" => self
                .ocids
                .get(
                    ctx,
                    &KINDS[0],
                    input.param("repositoryId").unwrap_or_default(),
                )
                .ok(),
            _ => None,
        };
        let mut out = self
            .ocids
            .serve(ctx, &KINDS, op, input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("artifacts", op)))?;
        let sb = &ctx.sandbox;
        match op {
            "CreateContainerRepository"
            | "GetContainerRepository"
            | "UpdateContainerRepository" => {
                if let mcle_sdk::io::Body::Json(v) = &mut out.body {
                    if op == "CreateContainerRepository" {
                        self.images
                            .create_repository(sb, &registry_path(v))
                            .map_err(reg)?;
                    }
                    *v = self.counted(ctx, v.take());
                }
            }
            "DeleteContainerRepository" => {
                if let Some(r) = repo {
                    self.images.delete_repository(sb, &registry_path(&r));
                }
            }
            "ListContainerRepositories" => {
                if let mcle_sdk::io::Body::Json(v) = &mut out.body {
                    let items: Vec<Value> = match v.take() {
                        Value::Array(a) => a.into_iter().map(|r| self.counted(ctx, r)).collect(),
                        _ => Vec::new(),
                    };
                    let sum = |k: &str| items.iter().filter_map(|r| r[k].as_u64()).sum::<u64>();
                    *v = json!({
                        "repositoryCount": items.len(),
                        "imageCount": sum("imageCount"),
                        "layerCount": sum("layerCount"),
                        "layersSizeInBytes": sum("layersSizeInBytes"),
                        "remainingItemsCount": 0,
                        "items": items,
                    });
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Artifacts {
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
        self.handle(ctx, meta.name, &input)
    }
}
