#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_registry::{Image, RegistryEngine, RegistryError};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Repository records are generic CRUD. A Docker repository's images are registry engine
/// repositories named `{project}/{repository}/{image}`, where pushes to
/// `localhost:5000/{project}/{repository}/{image}` put them.
pub struct ArtifactRegistry {
    generic: GenericCrudFacade,
    images: RegistryEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(ArtifactRegistry {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        images: RegistryEngine::new(host),
        host: host.clone(),
    })
}

fn not_found(what: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("Requested entity was not found: {what}"),
    )
    .with_code("NOT_FOUND")
}

fn time(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

const ANNOTATION: &str = "ar_annotation";

/// The protobuf clients send enums as numbers.
fn one_of(v: &Value, names: &[&str]) -> bool {
    v.as_str().is_some_and(|s| names.contains(&s))
        || v.as_u64()
            .is_some_and(|n| n >= 1 && n <= names.len() as u64)
}

fn check_cleanup(policies: &Value) -> Result<(), CloudError> {
    for (id, p) in policies.as_object().into_iter().flatten() {
        let condition = p["condition"].is_object();
        let recent = p["mostRecentVersions"].is_object();
        let action = one_of(&p["action"], &["DELETE", "KEEP"]);
        let deletes = p["action"] == json!("DELETE") || p["action"] == json!(1);
        if !action || condition == recent || (recent && deletes) {
            return Err(CloudError::invalid(format!(
                "Cleanup policy {id} needs an action of DELETE or KEEP with a condition, or KEEP with mostRecentVersions."
            ))
            .with_code("INVALID_ARGUMENT"));
        }
    }
    Ok(())
}

fn check_rule(rule: &Value, complete: bool) -> Result<(), CloudError> {
    let action = &rule["action"];
    let operation = &rule["operation"];
    let bad = (complete || !action.is_null()) && !one_of(action, &["ALLOW", "DENY"])
        || !operation.is_null() && !one_of(operation, &["DOWNLOAD"]);
    if bad {
        return Err(
            CloudError::invalid("A rule has an action of ALLOW or DENY, on DOWNLOAD.")
                .with_code("INVALID_ARGUMENT"),
        );
    }
    Ok(())
}

/// The package id of an image name in resource names: slashes are escaped.
fn package_id(image: &str) -> String {
    image.replace('/', "%2F")
}

fn image_name(package_id: &str) -> String {
    package_id.replace("%2F", "/").replace("%2f", "/")
}

fn reg(e: RegistryError) -> CloudError {
    match e {
        RegistryError::NameUnknown | RegistryError::ManifestUnknown => not_found(&e.message()),
        e => CloudError::invalid(e.message()).with_code("INVALID_ARGUMENT"),
    }
}

/// A slice of `items` from a `pageToken` offset, and the next token.
fn page<T: Clone>(items: &[T], input: &OpInput) -> (Vec<T>, Option<String>) {
    let start: usize = input
        .query("pageToken")
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    let size: usize = input
        .query("pageSize")
        .and_then(|t| t.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(1000);
    let end = start.saturating_add(size).min(items.len());
    let next = (end < items.len()).then(|| end.to_string());
    (items.get(start..end).unwrap_or_default().to_vec(), next)
}

fn listing(field: &str, items: Vec<Value>, next: Option<String>) -> Value {
    let mut out = json!({ field: items });
    if let Some(n) = next {
        out["nextPageToken"] = json!(n);
    }
    out
}

fn done(name: &str) -> Value {
    let parent = name.split("/repositories/").next().unwrap_or(name);
    json!({
        "name": format!("{parent}/operations/{}", name.len()),
        "done": true,
        "metadata": {"@type": "type.googleapis.com/google.devtools.artifactregistry.v1.OperationMetadata"},
        "response": {"@type": "type.googleapis.com/google.protobuf.Empty"},
    })
}

impl ArtifactRegistry {
    /// The repository's resource name, after checking it exists.
    fn repository(&self, ctx: &RequestContext, input: &OpInput) -> Result<String, CloudError> {
        let p = |k| input.param(k).unwrap_or_default();
        let name = format!(
            "projects/{}/locations/{}/repositories/{}",
            p("projectsId"),
            p("locationsId"),
            p("repositoriesId")
        );
        let exists = self
            .generic
            .engine()
            .list_all_with_id_prefix(&ctx.sandbox, &name)
            .iter()
            .any(|r| r.id == name);
        if exists {
            Ok(name)
        } else {
            Err(not_found(&name))
        }
    }

    /// `{project}/{repository}/`, the prefix of the repository's images in the engine.
    fn prefix(input: &OpInput) -> String {
        format!(
            "{}/{}/",
            input.param("projectsId").unwrap_or_default(),
            input.param("repositoriesId").unwrap_or_default()
        )
    }

    fn uri(input: &OpInput, image: &str) -> String {
        let host = mcle_engine_registry::endpoint().unwrap_or_else(|| {
            format!(
                "{}-docker.pkg.dev",
                input.param("locationsId").unwrap_or_default()
            )
        });
        format!("{host}/{}{image}", Self::prefix(input))
    }

    /// Every image of the repository: (image name, manifest).
    fn all(&self, ctx: &RequestContext, input: &OpInput) -> Vec<(String, Image)> {
        let prefix = Self::prefix(input);
        let mut out = Vec::new();
        for repo in self.images.repositories(&ctx.sandbox, None, None) {
            let Some(image) = repo.strip_prefix(&prefix) else {
                continue;
            };
            for i in self.images.images(&ctx.sandbox, &repo).unwrap_or_default() {
                out.push((image.to_string(), i));
            }
        }
        out
    }

    fn docker_image(&self, base: &str, input: &OpInput, image: &str, i: &Image) -> Value {
        json!({
            "name": format!("{base}/dockerImages/{}@{}", package_id(image), i.digest),
            "uri": format!("{}@{}", Self::uri(input, image), i.digest),
            "tags": i.tags,
            "imageSizeBytes": i.size.to_string(),
            "uploadTime": time(i.pushed),
            "mediaType": i.media_type,
            "updateTime": time(i.pushed),
        })
    }

    fn annotate(&self, ctx: &RequestContext, name: &str, notes: &Value) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if let Some(record) = engine.get(sb, ANNOTATION, name) {
            engine.replace(sb, record, notes.clone())?;
        } else {
            let target = CrudTarget {
                id: name.to_string(),
                name: name.to_string(),
                parent: String::new(),
            };
            engine.create(sb, ANNOTATION, &target, notes.clone())?;
        }
        Ok(())
    }

    /// Adds the annotations set on packages and versions to what is listed or read.
    fn annotated(&self, ctx: &RequestContext, out: &mut Value) {
        let add = |v: &mut Value| {
            let name = v["name"].as_str().unwrap_or_default().to_string();
            if let Some(r) = self.generic.engine().get(&ctx.sandbox, ANNOTATION, &name) {
                v["annotations"] = r.body;
            }
        };
        if out["name"].is_string() {
            add(out);
        }
        for field in ["packages", "versions"] {
            if let Some(items) = out.get_mut(field).and_then(Value::as_array_mut) {
                items.iter_mut().for_each(add);
            }
        }
    }

    fn version(base: &str, image: &str, i: &Image) -> Value {
        let pkg = format!("{base}/packages/{}", package_id(image));
        let name = format!("{pkg}/versions/{}", i.digest);
        let tags: Vec<Value> = i
            .tags
            .iter()
            .map(|t| json!({"name": format!("{pkg}/tags/{t}"), "version": name}))
            .collect();
        json!({
            "name": name,
            "createTime": time(i.pushed),
            "updateTime": time(i.pushed),
            "relatedTags": tags,
        })
    }

    fn images_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let base = self.repository(ctx, input)?;
        let sb = &ctx.sandbox;
        let repo_of = |pkg: &str| format!("{}{pkg}", Self::prefix(input));
        let pkg = image_name(input.param("packagesId").unwrap_or_default());
        let op = op.trim_start_matches("projects.locations.repositories.");
        match op {
            "dockerImages.list" => {
                let all: Vec<Value> = self
                    .all(ctx, input)
                    .iter()
                    .map(|(n, i)| self.docker_image(&base, input, n, i))
                    .collect();
                let (items, next) = page(&all, input);
                Ok(listing("dockerImages", items, next))
            }
            "dockerImages.get" => {
                let id = &image_name(input.param("dockerImagesId").unwrap_or_default());
                let (image, reference) = id
                    .rsplit_once('@')
                    .or_else(|| id.rsplit_once(':'))
                    .ok_or_else(|| not_found(id))?;
                let (digest, _) = self
                    .images
                    .manifest(sb, &repo_of(image), reference)
                    .map_err(reg)?;
                let all = self.images.images(sb, &repo_of(image)).map_err(reg)?;
                let i = all
                    .iter()
                    .find(|i| i.digest == digest)
                    .ok_or_else(|| not_found(id))?;
                Ok(self.docker_image(&base, input, image, i))
            }
            "packages.list" => {
                let mut names: Vec<String> =
                    self.all(ctx, input).into_iter().map(|(n, _)| n).collect();
                names.dedup();
                let all: Vec<Value> = names
                    .iter()
                    .map(|n| {
                        let created = self.images.created(sb, &repo_of(n)).map(time);
                        json!({"name": format!("{base}/packages/{}", package_id(n)), "createTime": created, "updateTime": created})
                    })
                    .collect();
                let (items, next) = page(&all, input);
                Ok(listing("packages", items, next))
            }
            "packages.get" => {
                let created = self
                    .images
                    .created(sb, &repo_of(&pkg))
                    .ok_or_else(|| not_found(&pkg))?;
                Ok(
                    json!({"name": format!("{base}/packages/{}", package_id(&pkg)), "createTime": time(created), "updateTime": time(created)}),
                )
            }
            "packages.patch" | "packages.versions.patch" => {
                let version = op.contains(".versions.");
                let digest = input.param("versionsId").unwrap_or_default();
                let images = self.images.images(sb, &repo_of(&pkg)).map_err(reg)?;
                let mut body = if version {
                    let i = images
                        .iter()
                        .find(|i| i.digest == digest)
                        .ok_or_else(|| not_found(digest))?;
                    Self::version(&base, &pkg, i)
                } else {
                    json!({"name": format!("{base}/packages/{}", package_id(&pkg))})
                };
                let mask = input.query("updateMask").unwrap_or_default();
                if mask.is_empty() || mask.split(',').any(|f| f.trim() != "annotations") {
                    return Err(CloudError::invalid("Only annotations can be updated.")
                        .with_code("INVALID_ARGUMENT"));
                }
                let name = body["name"].as_str().unwrap_or_default().to_string();
                let notes = input.body["annotations"].clone();
                self.annotate(ctx, &name, &notes)?;
                body["annotations"] = notes;
                Ok(body)
            }
            "packages.versions.batchDelete" => {
                let images = self.images.images(sb, &repo_of(&pkg)).map_err(reg)?;
                let mut digests = Vec::new();
                for name in input.body["names"].as_array().into_iter().flatten() {
                    let name = name.as_str().unwrap_or_default();
                    let digest = name.rsplit('/').next().unwrap_or_default();
                    if !images.iter().any(|i| i.digest == digest) {
                        return Err(not_found(name));
                    }
                    digests.push(digest.to_string());
                }
                if input.body["validateOnly"] != json!(true) {
                    for d in digests {
                        self.images
                            .delete_manifest(sb, &repo_of(&pkg), &d)
                            .map_err(reg)?;
                    }
                }
                Ok(done(&base))
            }
            "packages.delete" => {
                if !self.images.delete_repository(sb, &repo_of(&pkg)) {
                    return Err(not_found(&pkg));
                }
                Ok(done(&base))
            }
            "packages.versions.list" => {
                let all: Vec<Value> = self
                    .images
                    .images(sb, &repo_of(&pkg))
                    .map_err(reg)?
                    .iter()
                    .map(|i| Self::version(&base, &pkg, i))
                    .collect();
                let (items, next) = page(&all, input);
                Ok(listing("versions", items, next))
            }
            "packages.versions.get" | "packages.versions.delete" => {
                let v = input.param("versionsId").unwrap_or_default();
                let all = self.images.images(sb, &repo_of(&pkg)).map_err(reg)?;
                let i = all
                    .iter()
                    .find(|i| i.digest == v)
                    .ok_or_else(|| not_found(v))?;
                if op.ends_with("delete") {
                    if !i.tags.is_empty() && input.query("force") != Some("true") {
                        return Err(CloudError::new(
                            ErrorKind::Conflict,
                            "Cannot delete a version with tags; delete its tags or use force",
                        )
                        .with_code("FAILED_PRECONDITION"));
                    }
                    self.images
                        .delete_manifest(sb, &repo_of(&pkg), v)
                        .map_err(reg)?;
                    return Ok(done(&base));
                }
                Ok(Self::version(&base, &pkg, i))
            }
            "packages.tags.list" => {
                let pkg_name = format!("{base}/packages/{}", package_id(&pkg));
                let all: Vec<Value> = self
                    .images
                    .images(sb, &repo_of(&pkg))
                    .map_err(reg)?
                    .iter()
                    .flat_map(|i| {
                        i.tags.iter().map(|t| {
                            json!({"name": format!("{pkg_name}/tags/{t}"), "version": format!("{pkg_name}/versions/{}", i.digest)})
                        }).collect::<Vec<_>>()
                    })
                    .collect();
                let (items, next) = page(&all, input);
                Ok(listing("tags", items, next))
            }
            "packages.tags.get" | "packages.tags.delete" => {
                let t = input.param("tagsId").unwrap_or_default();
                let (digest, _) = self.images.manifest(sb, &repo_of(&pkg), t).map_err(reg)?;
                let pkg_name = format!("{base}/packages/{}", package_id(&pkg));
                if op.ends_with("delete") {
                    self.images
                        .delete_manifest(sb, &repo_of(&pkg), t)
                        .map_err(reg)?;
                    return Ok(json!({}));
                }
                Ok(
                    json!({"name": format!("{pkg_name}/tags/{t}"), "version": format!("{pkg_name}/versions/{digest}")}),
                )
            }
            "packages.tags.create" | "packages.tags.patch" => {
                let t = input
                    .query("tagId")
                    .or_else(|| input.param("tagsId"))
                    .ok_or_else(|| {
                        CloudError::invalid("tagId is required").with_code("INVALID_ARGUMENT")
                    })?;
                let version = input
                    .body
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let digest = version.rsplit('/').next().unwrap_or_default();
                self.images
                    .set_tag(sb, &repo_of(&pkg), t, digest)
                    .map_err(reg)?;
                let pkg_name = format!("{base}/packages/{}", package_id(&pkg));
                Ok(
                    json!({"name": format!("{pkg_name}/tags/{t}"), "version": format!("{pkg_name}/versions/{digest}")}),
                )
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }

    /// Points a repository's `registryUri` at the local registry.
    fn decorate(&self, out: &mut OpOutput) {
        let Some(host) = mcle_engine_registry::endpoint() else {
            return;
        };
        let fix = |r: &mut Value| {
            let Some(name) = r.get("name").and_then(Value::as_str) else {
                return;
            };
            let parts: Vec<&str> = name.split('/').collect();
            if let [_, project, _, _, _, repo] = parts[..] {
                // Clients that ask for `enum-encoding=int` send and read DOCKER as 1.
                let f = r.get("format");
                if f.and_then(Value::as_str) == Some("DOCKER")
                    || f.and_then(Value::as_i64) == Some(1)
                {
                    r["registryUri"] = json!(format!("{host}/{project}/{repo}"));
                }
            }
        };
        if let mcle_sdk::io::Body::Json(v) = &mut out.body {
            match v.get_mut("repositories").and_then(Value::as_array_mut) {
                Some(a) => a.iter_mut().for_each(fix),
                None => fix(v),
            }
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for ArtifactRegistry {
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
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = self
                .generic
                .engine()
                .list_all_with_id_prefix(&ctx.sandbox, &name)
                .iter()
                .any(|r| r.id == name);
            if !exists {
                return Err(CloudError::new(
                    ErrorKind::NotFound,
                    format!("Resource '{name}' was not found"),
                )
                .with_code("NOT_FOUND"));
            }
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        if [".dockerImages.", ".packages."]
            .iter()
            .any(|p| meta.name.contains(p))
        {
            let mut out = self.images_op(ctx, meta.name, &input)?;
            self.annotated(ctx, &mut out);
            return Ok(OpOutput::json(out));
        }
        if meta.name.contains(".rules.") {
            self.repository(ctx, &input)?;
            if meta.name.ends_with(".create") || meta.name.ends_with(".patch") {
                check_rule(&input.body, meta.name.ends_with(".create"))?;
            }
        }
        if matches!(
            meta.name,
            "projects.locations.repositories.create" | "projects.locations.repositories.patch"
        ) {
            check_cleanup(&input.body["cleanupPolicies"])?;
        }
        let paged = meta.name == "projects.locations.repositories.list";
        let query = input.clone();
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        if paged {
            if let mcle_sdk::io::Body::Json(v) = &mut out.body {
                let all = v["repositories"].as_array().cloned().unwrap_or_default();
                let (items, next) = page(&all, &query);
                *v = listing("repositories", items, next);
            }
        }
        if meta.name.ends_with(".get") || meta.name.ends_with(".list") {
            self.decorate(&mut out);
        }
        Ok(out)
    }
}
