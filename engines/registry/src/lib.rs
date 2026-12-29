#![forbid(unsafe_code)]
//! OCI image repositories shared by every container registry facade and by the OCI
//! distribution wire server: content-addressed blobs, resumable uploads, manifests by digest,
//! tags and referrers.

use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest as _;
use std::collections::BTreeMap;
use std::sync::Mutex;
use time::OffsetDateTime;

const BLOBS: &str = "registry-blobs";
const UPLOADS: &str = "registry-uploads";
const REPOS: &str = "registry-repos";

pub const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
pub const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
pub const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";

static WRITE: Mutex<()> = Mutex::new(());
static ENDPOINT: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Records the `host:port` the registry is served on, for facades that hand it to clients.
pub fn advertise(endpoint: &str) {
    if let Ok(mut e) = ENDPOINT.write() {
        *e = Some(endpoint.to_string());
    }
}

const TOKEN_PREFIX: &str = "mcle.";

/// A registry access token for `sb`, as the token endpoint issues it.
pub fn token(sb: &SandboxId) -> String {
    use base64::Engine as _;
    format!(
        "{TOKEN_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sb.0.as_bytes())
    )
}

/// The sandbox a token from [`token`] was issued for.
pub fn token_sandbox(t: &str) -> Option<SandboxId> {
    use base64::Engine as _;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(t.strip_prefix(TOKEN_PREFIX)?)
        .ok()?;
    Some(SandboxId(String::from_utf8(raw).ok()?))
}

/// The `host:port` the registry is served on, once a server has started.
pub fn endpoint() -> Option<String> {
    ENDPOINT.read().ok()?.clone()
}

/// Whether `host` names the registry served here.
pub fn is_endpoint(host: &str) -> bool {
    endpoint().is_some_and(|e| {
        let port = e.rsplit_once(':').map(|(_, p)| p);
        host == e
            || host.rsplit_once(':').is_some_and(|(h, p)| {
                Some(p) == port && matches!(h, "localhost" | "127.0.0.1" | "[::1]")
            })
    })
}

/// How a container daemon on this machine pulls `path` (`repo:tag`) of `sb`: the reference,
/// and the token that is both user name and password. `None` when no registry is served.
pub fn local_pull(sb: &SandboxId, path: &str) -> Option<(String, String)> {
    let endpoint = endpoint()?;
    let (_, port) = endpoint.rsplit_once(':')?;
    Some((format!("127.0.0.1:{port}/{path}"), token(sb)))
}

mod b64 {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD
            .decode(s)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    BlobUnknown,
    BlobUploadUnknown,
    BlobUploadInvalid(String),
    DigestInvalid,
    ManifestUnknown,
    ManifestInvalid(String),
    ManifestBlobUnknown(String),
    NameUnknown,
    NameInvalid,
    TagInvalid,
    Internal(String),
}

impl RegistryError {
    /// The distribution-spec error code.
    pub fn code(&self) -> &'static str {
        match self {
            RegistryError::BlobUnknown => "BLOB_UNKNOWN",
            RegistryError::BlobUploadUnknown => "BLOB_UPLOAD_UNKNOWN",
            RegistryError::BlobUploadInvalid(_) => "BLOB_UPLOAD_INVALID",
            RegistryError::DigestInvalid => "DIGEST_INVALID",
            RegistryError::ManifestUnknown => "MANIFEST_UNKNOWN",
            RegistryError::ManifestInvalid(_) => "MANIFEST_INVALID",
            RegistryError::ManifestBlobUnknown(_) => "MANIFEST_BLOB_UNKNOWN",
            RegistryError::NameUnknown => "NAME_UNKNOWN",
            RegistryError::NameInvalid => "NAME_INVALID",
            RegistryError::TagInvalid => "TAG_INVALID",
            RegistryError::Internal(_) => "UNKNOWN",
        }
    }

    pub fn message(&self) -> String {
        match self {
            RegistryError::BlobUnknown => "blob unknown to registry".into(),
            RegistryError::BlobUploadUnknown => "blob upload unknown to registry".into(),
            RegistryError::BlobUploadInvalid(m) => format!("blob upload invalid: {m}"),
            RegistryError::DigestInvalid => "provided digest did not match uploaded content".into(),
            RegistryError::ManifestUnknown => "manifest unknown".into(),
            RegistryError::ManifestInvalid(m) => format!("manifest invalid: {m}"),
            RegistryError::ManifestBlobUnknown(d) => format!("blob unknown to registry: {d}"),
            RegistryError::NameUnknown => "repository name not known to registry".into(),
            RegistryError::NameInvalid => "invalid repository name".into(),
            RegistryError::TagInvalid => "manifest tag did not match URI".into(),
            RegistryError::Internal(m) => m.clone(),
        }
    }
}

impl From<CloudError> for RegistryError {
    fn from(e: CloudError) -> Self {
        RegistryError::Internal(e.message)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Blob {
    #[serde(with = "b64")]
    data: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Upload {
    repo: String,
    #[serde(with = "b64")]
    data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub media_type: String,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
    #[serde(with = "time::serde::rfc3339")]
    pub pushed: OffsetDateTime,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Repo {
    #[serde(with = "time::serde::rfc3339::option", default)]
    created: Option<OffsetDateTime>,
    manifests: BTreeMap<String, Manifest>,
    tags: BTreeMap<String, String>,
    /// Facade attributes of the repository (key ``), a tag (`tag:<name>`) or a manifest
    /// (`manifest:<digest>`).
    #[serde(default)]
    meta: BTreeMap<String, Value>,
}

/// One manifest in a repository, as registry facades list images.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub digest: String,
    pub tags: Vec<String>,
    pub media_type: String,
    pub artifact_type: Option<String>,
    /// Bytes of the manifest's config and layers (or, for an index, of its manifests).
    pub size: u64,
    pub pushed: OffsetDateTime,
}

/// A manifest whose `subject` is another manifest, as the referrers API lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Referrer {
    pub digest: String,
    pub media_type: String,
    pub size: u64,
    pub artifact_type: Option<String>,
    pub annotations: Option<Value>,
}

/// `sha256:<hex>` (or `sha512:<hex>`) of `data` under `algorithm`.
pub fn digest_with(algorithm: &str, data: &[u8]) -> Option<String> {
    let hex = match algorithm {
        "sha256" => hex(&sha2::Sha256::digest(data)),
        "sha512" => hex(&sha2::Sha512::digest(data)),
        _ => return None,
    };
    Some(format!("{algorithm}:{hex}"))
}

pub fn digest(data: &[u8]) -> String {
    digest_with("sha256", data).unwrap_or_default()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Whether `d` is a well-formed digest of a supported algorithm.
pub fn valid_digest(d: &str) -> bool {
    let Some((alg, hex)) = d.split_once(':') else {
        return false;
    };
    let len = match alg {
        "sha256" => 64,
        "sha512" => 128,
        _ => return false,
    };
    hex.len() == len && hex.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Repository names per the distribution spec: lowercase path components.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.split('/').all(|c| {
            !c.is_empty()
                && c.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
                })
                && c.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
                && c.bytes().last().is_some_and(|b| b.is_ascii_alphanumeric())
        })
}

pub fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && tag
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn descriptors(doc: &Value) -> Vec<(String, String, u64)> {
    let one = |d: &Value| {
        Some((
            d.get("digest")?.as_str()?.to_string(),
            d.get("mediaType")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            d.get("size").and_then(Value::as_u64).unwrap_or(0),
        ))
    };
    let mut out: Vec<_> = doc.get("config").and_then(one).into_iter().collect();
    for k in ["layers", "manifests", "blobs"] {
        if let Some(a) = doc.get(k).and_then(Value::as_array) {
            out.extend(a.iter().filter_map(one));
        }
    }
    out
}

fn is_index(media_type: &str, doc: &Value) -> bool {
    media_type == OCI_INDEX || media_type == DOCKER_LIST || doc.get("manifests").is_some()
}

fn artifact_type(doc: &Value) -> Option<String> {
    doc.get("artifactType")
        .or_else(|| doc.pointer("/config/mediaType"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub struct RegistryEngine {
    blobs: Store<Blob>,
    uploads: Store<Upload>,
    repos: Store<Repo>,
    host: Host,
}

impl RegistryEngine {
    pub fn new(host: &Host) -> Self {
        RegistryEngine {
            blobs: Store::new(host.state.clone(), BLOBS),
            uploads: Store::new(host.state.clone(), UPLOADS),
            repos: Store::new(host.state.clone(), REPOS),
            host: host.clone(),
        }
    }

    fn repo(&self, sb: &SandboxId, name: &str) -> Result<Repo, RegistryError> {
        self.repos.get(sb, name).ok_or(RegistryError::NameUnknown)
    }

    /// Creates an empty repository; false if it exists.
    pub fn create_repository(&self, sb: &SandboxId, name: &str) -> Result<bool, RegistryError> {
        if !valid_name(name) {
            return Err(RegistryError::NameInvalid);
        }
        let r = Repo {
            created: Some(self.host.clock.now()),
            ..Repo::default()
        };
        Ok(self.repos.insert_new(sb, name, &r)?)
    }

    pub fn repository_exists(&self, sb: &SandboxId, name: &str) -> bool {
        self.repos.get(sb, name).is_some()
    }

    /// Removes a repository with its manifests and tags. Blobs stay, shared by digest.
    pub fn delete_repository(&self, sb: &SandboxId, name: &str) -> bool {
        let _g = WRITE.lock();
        self.repos.delete(sb, name).is_some()
    }

    /// Repository names in order, after `last` and at most `n` of them.
    pub fn repositories(
        &self,
        sb: &SandboxId,
        last: Option<&str>,
        n: Option<usize>,
    ) -> Vec<String> {
        let mut names: Vec<String> = self
            .repos
            .list(sb, "")
            .into_iter()
            .map(|(k, _)| k)
            .filter(|k| last.is_none_or(|l| k.as_str() > l))
            .collect();
        names.sort();
        names.truncate(n.unwrap_or(usize::MAX));
        names
    }

    /// Tags of a repository in order, after `last` and at most `n` of them.
    pub fn tags(
        &self,
        sb: &SandboxId,
        name: &str,
        last: Option<&str>,
        n: Option<usize>,
    ) -> Result<Vec<String>, RegistryError> {
        let r = self.repo(sb, name)?;
        let mut t: Vec<String> = r
            .tags
            .into_keys()
            .filter(|k| last.is_none_or(|l| k.as_str() > l))
            .collect();
        t.truncate(n.unwrap_or(usize::MAX));
        Ok(t)
    }

    pub fn blob(&self, sb: &SandboxId, digest: &str) -> Option<Vec<u8>> {
        self.blobs.get(sb, digest).map(|b| b.data)
    }

    pub fn blob_size(&self, sb: &SandboxId, digest: &str) -> Option<u64> {
        self.blob(sb, digest).map(|b| b.len() as u64)
    }

    pub fn delete_blob(&self, sb: &SandboxId, digest: &str) -> bool {
        self.blobs.delete(sb, digest).is_some()
    }

    /// Stores `data` under `expected` after checking the digest.
    pub fn put_blob(
        &self,
        sb: &SandboxId,
        expected: &str,
        data: Vec<u8>,
    ) -> Result<(), RegistryError> {
        if !valid_digest(expected) {
            return Err(RegistryError::DigestInvalid);
        }
        let alg = expected.split(':').next().unwrap_or("sha256");
        if digest_with(alg, &data).as_deref() != Some(expected) {
            return Err(RegistryError::DigestInvalid);
        }
        self.blobs.put(sb, expected, &Blob { data })?;
        Ok(())
    }

    pub fn start_upload(&self, sb: &SandboxId, repo: &str) -> Result<String, RegistryError> {
        if !valid_name(repo) {
            return Err(RegistryError::NameInvalid);
        }
        let id = self.host.ids.uuid().to_string();
        let u = Upload {
            repo: repo.to_string(),
            data: Vec::new(),
        };
        self.uploads.put(sb, &id, &u)?;
        Ok(id)
    }

    /// Bytes received so far by an upload of `repo`.
    pub fn upload_size(&self, sb: &SandboxId, repo: &str, id: &str) -> Result<u64, RegistryError> {
        match self.uploads.get(sb, id) {
            Some(u) if u.repo == repo => Ok(u.data.len() as u64),
            _ => Err(RegistryError::BlobUploadUnknown),
        }
    }

    /// Appends a chunk; `start` is where the client says it goes, if it says. Returns the new size.
    pub fn append_upload(
        &self,
        sb: &SandboxId,
        repo: &str,
        id: &str,
        start: Option<u64>,
        chunk: &[u8],
    ) -> Result<u64, RegistryError> {
        let _g = WRITE.lock();
        let mut u = match self.uploads.get(sb, id) {
            Some(u) if u.repo == repo => u,
            _ => return Err(RegistryError::BlobUploadUnknown),
        };
        if start.is_some_and(|s| s != u.data.len() as u64) {
            return Err(RegistryError::BlobUploadInvalid(
                "chunk out of order".into(),
            ));
        }
        u.data.extend_from_slice(chunk);
        self.uploads.put(sb, id, &u)?;
        Ok(u.data.len() as u64)
    }

    /// Completes an upload with an optional last chunk, storing the blob under `expected`.
    pub fn finish_upload(
        &self,
        sb: &SandboxId,
        repo: &str,
        id: &str,
        expected: &str,
        last: &[u8],
    ) -> Result<(), RegistryError> {
        let _g = WRITE.lock();
        let mut u = match self.uploads.get(sb, id) {
            Some(u) if u.repo == repo => u,
            _ => return Err(RegistryError::BlobUploadUnknown),
        };
        u.data.extend_from_slice(last);
        self.put_blob(sb, expected, u.data)?;
        self.uploads.delete(sb, id);
        Ok(())
    }

    pub fn cancel_upload(&self, sb: &SandboxId, repo: &str, id: &str) -> bool {
        match self.uploads.get(sb, id) {
            Some(u) if u.repo == repo => self.uploads.delete(sb, id).is_some(),
            _ => false,
        }
    }

    /// Stores a manifest under its digest and, when `reference` is a tag, points the tag at
    /// it. Creates the repository on first push. Returns the digest.
    pub fn put_manifest(
        &self,
        sb: &SandboxId,
        repo: &str,
        reference: &str,
        media_type: Option<&str>,
        data: Vec<u8>,
    ) -> Result<String, RegistryError> {
        if !valid_name(repo) {
            return Err(RegistryError::NameInvalid);
        }
        let doc: Value = serde_json::from_slice(&data)
            .map_err(|e| RegistryError::ManifestInvalid(e.to_string()))?;
        let media_type = media_type
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .or_else(|| {
                doc.get("mediaType")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .ok_or_else(|| RegistryError::ManifestInvalid("no media type".into()))?;
        let digest = if valid_digest(reference) {
            let alg = reference.split(':').next().unwrap_or("sha256");
            if digest_with(alg, &data).as_deref() != Some(reference) {
                return Err(RegistryError::DigestInvalid);
            }
            reference.to_string()
        } else if valid_tag(reference) {
            digest(&data)
        } else {
            return Err(RegistryError::TagInvalid);
        };
        let _g = WRITE.lock();
        let mut r = self.repos.get(sb, repo).unwrap_or_else(|| Repo {
            created: Some(self.host.clock.now()),
            ..Repo::default()
        });
        let index = is_index(&media_type, &doc);
        for (d, _, _) in descriptors(&doc) {
            let known = if index {
                r.manifests.contains_key(&d)
            } else {
                self.blobs.get(sb, &d).is_some()
            };
            if !known {
                return Err(RegistryError::ManifestBlobUnknown(d));
            }
        }
        r.manifests.insert(
            digest.clone(),
            Manifest {
                media_type,
                data,
                pushed: self.host.clock.now(),
            },
        );
        if !valid_digest(reference) {
            r.tags.insert(reference.to_string(), digest.clone());
        }
        self.repos.put(sb, repo, &r)?;
        Ok(digest)
    }

    /// The manifest a tag or digest names, with its digest.
    pub fn manifest(
        &self,
        sb: &SandboxId,
        repo: &str,
        reference: &str,
    ) -> Result<(String, Manifest), RegistryError> {
        let r = self.repo(sb, repo)?;
        let digest = r
            .tags
            .get(reference)
            .cloned()
            .unwrap_or_else(|| reference.to_string());
        let m = r
            .manifests
            .get(&digest)
            .cloned()
            .ok_or(RegistryError::ManifestUnknown)?;
        Ok((digest, m))
    }

    /// Points `tag` at the manifest `digest`, which must exist.
    pub fn set_tag(
        &self,
        sb: &SandboxId,
        repo: &str,
        tag: &str,
        digest: &str,
    ) -> Result<(), RegistryError> {
        if !valid_tag(tag) {
            return Err(RegistryError::TagInvalid);
        }
        let _g = WRITE.lock();
        let mut r = self.repo(sb, repo)?;
        if !r.manifests.contains_key(digest) {
            return Err(RegistryError::ManifestUnknown);
        }
        r.tags.insert(tag.to_string(), digest.to_string());
        self.repos.put(sb, repo, &r)?;
        Ok(())
    }

    /// Deletes a manifest by digest, with the tags that point at it, or just a tag.
    pub fn delete_manifest(
        &self,
        sb: &SandboxId,
        repo: &str,
        reference: &str,
    ) -> Result<(), RegistryError> {
        let _g = WRITE.lock();
        let mut r = self.repo(sb, repo)?;
        if valid_digest(reference) {
            if r.manifests.remove(reference).is_none() {
                return Err(RegistryError::ManifestUnknown);
            }
            r.tags.retain(|_, d| d != reference);
        } else if r.tags.remove(reference).is_none() {
            return Err(RegistryError::ManifestUnknown);
        }
        self.repos.put(sb, repo, &r)?;
        Ok(())
    }

    /// Every manifest of a repository, newest first.
    pub fn images(&self, sb: &SandboxId, repo: &str) -> Result<Vec<Image>, RegistryError> {
        let r = self.repo(sb, repo)?;
        let mut out: Vec<Image> = r
            .manifests
            .iter()
            .map(|(d, m)| {
                let doc: Value = serde_json::from_slice(&m.data).unwrap_or(Value::Null);
                let mut tags: Vec<String> = r
                    .tags
                    .iter()
                    .filter(|(_, td)| *td == d)
                    .map(|(t, _)| t.clone())
                    .collect();
                tags.sort();
                Image {
                    digest: d.clone(),
                    tags,
                    media_type: m.media_type.clone(),
                    artifact_type: artifact_type(&doc),
                    size: descriptors(&doc).iter().map(|(_, _, s)| s).sum(),
                    pushed: m.pushed,
                }
            })
            .collect();
        out.sort_by(|a, b| b.pushed.cmp(&a.pushed).then(a.digest.cmp(&b.digest)));
        Ok(out)
    }

    /// Manifests in `repo` whose subject is `digest`, optionally of one artifact type.
    pub fn referrers(
        &self,
        sb: &SandboxId,
        repo: &str,
        digest: &str,
        artifact: Option<&str>,
    ) -> Result<Vec<Referrer>, RegistryError> {
        let Some(r) = self.repos.get(sb, repo) else {
            return Ok(Vec::new());
        };
        Ok(r.manifests
            .iter()
            .filter_map(|(d, m)| {
                let doc: Value = serde_json::from_slice(&m.data).ok()?;
                if doc.pointer("/subject/digest").and_then(Value::as_str) != Some(digest) {
                    return None;
                }
                let at = artifact_type(&doc);
                if artifact.is_some_and(|a| at.as_deref() != Some(a)) {
                    return None;
                }
                Some(Referrer {
                    digest: d.clone(),
                    media_type: m.media_type.clone(),
                    size: m.data.len() as u64,
                    artifact_type: at,
                    annotations: doc.get("annotations").cloned(),
                })
            })
            .collect())
    }

    pub fn meta(&self, sb: &SandboxId, repo: &str, key: &str) -> Option<Value> {
        self.repos.get(sb, repo)?.meta.get(key).cloned()
    }

    pub fn set_meta(
        &self,
        sb: &SandboxId,
        repo: &str,
        key: &str,
        v: Value,
    ) -> Result<(), RegistryError> {
        let _g = WRITE.lock();
        let mut r = self.repo(sb, repo)?;
        r.meta.insert(key.to_string(), v);
        self.repos.put(sb, repo, &r)?;
        Ok(())
    }

    pub fn created(&self, sb: &SandboxId, repo: &str) -> Option<OffsetDateTime> {
        self.repos.get(sb, repo)?.created
    }
}

impl mcle_sdk::Engine for RegistryEngine {
    fn name(&self) -> &'static str {
        "registry"
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn engine() -> (RegistryEngine, SandboxId) {
        let host = mcle_core::build_host(&mcle_core::CoreOptions {
            clock: "fixed:2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
        (RegistryEngine::new(&host), SandboxId::default())
    }

    fn image(e: &RegistryEngine, sb: &SandboxId, repo: &str, tag: &str) -> String {
        let layer = b"layer".to_vec();
        let config = b"{}".to_vec();
        let (ld, cd) = (digest(&layer), digest(&config));
        e.put_blob(sb, &ld, layer).unwrap();
        let id = e.start_upload(sb, repo).unwrap();
        e.append_upload(sb, repo, &id, Some(0), b"{").unwrap();
        e.finish_upload(sb, repo, &id, &cd, b"}").unwrap();
        let m = json!({
            "schemaVersion": 2,
            "mediaType": OCI_MANIFEST,
            "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": cd, "size": 2},
            "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar", "digest": ld, "size": 5}],
        });
        e.put_manifest(
            sb,
            repo,
            tag,
            Some(OCI_MANIFEST),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap()
    }

    // verifies(L2)
    #[test]
    fn pushes_and_pulls_an_image_by_tag_and_digest() {
        let (e, sb) = engine();
        let d = image(&e, &sb, "team/app", "v1");
        let (got, m) = e.manifest(&sb, "team/app", "v1").unwrap();
        assert_eq!(got, d);
        assert_eq!(digest(&m.data), d);
        assert_eq!(e.manifest(&sb, "team/app", &d).unwrap().0, d);
        assert_eq!(e.tags(&sb, "team/app", None, None).unwrap(), ["v1"]);
        assert_eq!(e.repositories(&sb, None, None), ["team/app"]);
        let imgs = e.images(&sb, "team/app").unwrap();
        assert_eq!(
            (imgs[0].size, imgs[0].tags.clone()),
            (7, vec!["v1".to_string()])
        );
    }

    // verifies(L2)
    #[test]
    fn rejects_bad_digests_and_missing_blobs() {
        let (e, sb) = engine();
        assert_eq!(
            e.put_blob(&sb, &digest(b"x"), b"y".to_vec()),
            Err(RegistryError::DigestInvalid)
        );
        let m = json!({"schemaVersion": 2, "mediaType": OCI_MANIFEST,
            "config": {"digest": digest(b"nope"), "size": 4}, "layers": []});
        let r = e.put_manifest(&sb, "app", "v1", None, serde_json::to_vec(&m).unwrap());
        assert!(matches!(r, Err(RegistryError::ManifestBlobUnknown(_))));
        let id = e.start_upload(&sb, "app").unwrap();
        e.append_upload(&sb, "app", &id, None, b"ab").unwrap();
        assert!(matches!(
            e.append_upload(&sb, "app", &id, Some(0), b"c"),
            Err(RegistryError::BlobUploadInvalid(_))
        ));
        assert_eq!(
            e.upload_size(&sb, "other", &id),
            Err(RegistryError::BlobUploadUnknown)
        );
        assert!(!valid_name("App"));
        assert!(!valid_tag("-x"));
    }

    // verifies(L2)
    #[test]
    fn deletes_tags_and_manifests_and_lists_referrers() {
        let (e, sb) = engine();
        let d = image(&e, &sb, "app", "v1");
        let sig = json!({"schemaVersion": 2, "mediaType": OCI_MANIFEST,
            "artifactType": "application/vnd.example.sig",
            "config": {"mediaType": "application/vnd.oci.empty.v1+json", "digest": digest(b"{}"), "size": 2},
            "layers": [], "subject": {"mediaType": OCI_MANIFEST, "digest": d, "size": 1}});
        let sd = e
            .put_manifest(
                &sb,
                "app",
                &digest(&serde_json::to_vec(&sig).unwrap()),
                None,
                serde_json::to_vec(&sig).unwrap(),
            )
            .unwrap();
        let refs = e.referrers(&sb, "app", &d, None).unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].digest, sd);
        assert!(e
            .referrers(&sb, "app", &d, Some("other"))
            .unwrap()
            .is_empty());
        e.delete_manifest(&sb, "app", "v1").unwrap();
        assert!(e.manifest(&sb, "app", &d).is_ok());
        e.delete_manifest(&sb, "app", &d).unwrap();
        assert_eq!(
            e.manifest(&sb, "app", &d),
            Err(RegistryError::ManifestUnknown)
        );
    }
}
