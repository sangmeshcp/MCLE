#![forbid(unsafe_code)]
//! OCI File Storage: file systems, mount targets, export sets, exports and snapshots as a
//! control plane. No NFS is served.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, conflict, invalid, Kind, Ocids};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const fn kind(
    noun: &'static str,
    plural: &'static str,
    param: &'static str,
    ocid: &'static str,
) -> Kind {
    Kind::new(noun, plural, param, ocid, "ACTIVE").with_tombstone("DELETED")
}

static FILE_SYSTEM: Kind = kind("FileSystem", "FileSystems", "fileSystemId", "filesystem");
static MOUNT_TARGET: Kind = kind(
    "MountTarget",
    "MountTargets",
    "mountTargetId",
    "mounttarget",
);
static EXPORT_SET: Kind = kind("ExportSet", "ExportSets", "exportSetId", "exportset");
static EXPORT: Kind = kind("Export", "Exports", "exportId", "export");
static SNAPSHOT: Kind = kind("Snapshot", "Snapshots", "snapshotId", "snapshot");
/// The network's subnets, as the core service stores them.
static SUBNET: Kind = Kind::new("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE");

/// Makes a check and the write it allows one step.
static WRITES: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    WRITES.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Files {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Files {
        ocids: Ocids::new(host),
    })
}

fn text<'a>(body: &'a Value, key: &str) -> &'a str {
    body[key].as_str().unwrap_or_default()
}

fn required(body: &Value, keys: &[&str]) -> Result<(), CloudError> {
    match keys.iter().find(|k| text(body, k).is_empty()) {
        Some(k) => Err(invalid(format!("{k} is required"))),
        None => Ok(()),
    }
}

/// Refuses every member but `known`, so nothing is accepted and then ignored.
fn only(body: &Value, known: &[&str]) -> Result<(), CloudError> {
    let unknown = body.as_object().into_iter().flatten().find(|(k, v)| {
        !known.contains(&k.as_str())
            && !v.is_null()
            && **v != json!(false)
            && v.as_array().is_none_or(|a| !a.is_empty())
            && v.as_object().is_none_or(|o| !o.is_empty())
    });
    match unknown {
        Some((k, _)) => Err(invalid(format!("MCLE does not support {k}"))),
        None => Ok(()),
    }
}

/// `body` without its null members, as a map.
fn members(body: &Value, known: &[&str]) -> Map<String, Value> {
    body.as_object()
        .into_iter()
        .flatten()
        .filter(|(k, v)| known.contains(&k.as_str()) && !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// A complete `ClientOptions`, with the documented defaults.
fn client(option: &Value) -> Result<Value, CloudError> {
    only(
        option,
        &[
            "source",
            "requirePrivilegedSourcePort",
            "access",
            "identitySquash",
            "anonymousUid",
            "anonymousGid",
            "isAnonymousAccessAllowed",
            "allowedAuth",
        ],
    )?;
    let source = text(option, "source");
    let (address, bits) = source.split_once('/').unwrap_or((source, ""));
    let ip = address.parse::<std::net::IpAddr>();
    let most = if ip.as_ref().is_ok_and(|a| a.is_ipv6()) {
        128
    } else {
        32
    };
    if ip.is_err() || (!bits.is_empty() && bits.parse::<u8>().map_or(true, |b| b > most)) {
        return Err(invalid("source must be an IP address or CIDR block"));
    }
    let mut out = json!({
        "source": source,
        "requirePrivilegedSourcePort": true,
        "access": "READ_WRITE",
        "identitySquash": "ROOT",
        "anonymousUid": 65534,
        "anonymousGid": 65534,
        "isAnonymousAccessAllowed": false,
        "allowedAuth": ["SYS"],
    });
    for (k, v) in option.as_object().into_iter().flatten() {
        if !v.is_null() {
            out[k] = v.clone();
        }
    }
    if !["READ_WRITE", "READ_ONLY"].contains(&text(&out, "access"))
        || !["NONE", "ROOT", "ALL"].contains(&text(&out, "identitySquash"))
        || out["allowedAuth"] != json!(["SYS"])
    {
        return Err(invalid(
            "access is READ_WRITE or READ_ONLY, identitySquash NONE, ROOT or ALL, and MCLE \
             allows only SYS authentication",
        ));
    }
    Ok(out)
}

fn export_options(sent: &Value) -> Result<Value, CloudError> {
    let Some(list) = sent.as_array() else {
        let mut open = client(&json!({"source": "0.0.0.0/0"}))?;
        open["requirePrivilegedSourcePort"] = json!(false);
        open["identitySquash"] = json!("NONE");
        return Ok(json!([open]));
    };
    Ok(Value::Array(
        list.iter().map(client).collect::<Result<_, _>>()?,
    ))
}

fn check_path(path: &str) -> Result<(), CloudError> {
    let ok = path.starts_with('/')
        && path.len() <= 1024
        && (path == "/" || !path.ends_with('/'))
        && !path.contains("//")
        && !path.split('/').any(|p| p == "." || p == "..");
    ok.then_some(()).ok_or_else(|| {
        invalid("path must start with a slash, not end with one, and hold no empty, . or .. part")
    })
}

const TAGS: [&str; 2] = ["freeformTags", "definedTags"];

impl Files {
    fn create_file_system(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        const KNOWN: [&str; 5] = [
            "availabilityDomain",
            "compartmentId",
            "displayName",
            "freeformTags",
            "definedTags",
        ];
        only(body, &KNOWN)?;
        required(body, &["availabilityDomain", "compartmentId"])?;
        let mut b = members(body, &KNOWN);
        b.entry("displayName")
            .or_insert_with(|| json!(format!("FileSystem-{}", self.ocids.now())));
        for (k, v) in [
            ("meteredBytes", json!(0)),
            ("isCloneParent", json!(false)),
            ("isHydrated", json!(true)),
            ("lifecycleDetails", json!("")),
        ] {
            b.insert(k.into(), v);
        }
        self.ocids.create(ctx, &FILE_SYSTEM, b)
    }

    fn create_mount_target(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        const KNOWN: [&str; 7] = [
            "availabilityDomain",
            "compartmentId",
            "subnetId",
            "displayName",
            "nsgIds",
            "freeformTags",
            "definedTags",
        ];
        only(body, &KNOWN)?;
        required(body, &["availabilityDomain", "compartmentId", "subnetId"])?;
        let subnet = self.ocids.get(ctx, &SUBNET, text(body, "subnetId"))?;
        let mut b = members(body, &KNOWN);
        let name = b
            .entry("displayName")
            .or_insert_with(|| json!(format!("MountTarget-{}", self.ocids.now())))
            .as_str()
            .unwrap_or_default()
            .to_string();
        let set = self.ocids.new_ocid(ctx, EXPORT_SET.ocid);
        let mut s = Map::new();
        for (k, v) in [
            ("id", json!(set)),
            ("availabilityDomain", body["availabilityDomain"].clone()),
            ("compartmentId", body["compartmentId"].clone()),
            ("displayName", json!(format!("{name} - export set"))),
            ("vcnId", subnet["vcnId"].clone()),
            // The documented defaults, as large as the counters go.
            ("maxFsStatBytes", json!(9_223_372_036_854_775_807_i64)),
            ("maxFsStatFiles", json!(9_223_372_036_854_775_807_i64)),
        ] {
            s.insert(k.into(), v);
        }
        self.ocids.create(ctx, &EXPORT_SET, s)?;
        b.entry("nsgIds").or_insert_with(|| json!([]));
        b.insert("exportSetId".into(), json!(set));
        b.insert("privateIpIds".into(), json!([]));
        b.insert("securityAttributes".into(), json!({}));
        b.insert("lifecycleDetails".into(), json!(""));
        self.ocids.create(ctx, &MOUNT_TARGET, b)
    }

    fn create_export(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        const KNOWN: [&str; 4] = ["exportSetId", "fileSystemId", "path", "exportOptions"];
        only(body, &KNOWN)?;
        required(body, &["exportSetId", "fileSystemId", "path"])?;
        let path = text(body, "path");
        check_path(path)?;
        let set = self.live(ctx, &EXPORT_SET, text(body, "exportSetId"))?;
        let fs = self.live(ctx, &FILE_SYSTEM, text(body, "fileSystemId"))?;
        if set["availabilityDomain"] != fs["availabilityDomain"] {
            return Err(invalid(
                "The file system and the mount target are in different availability domains",
            ));
        }
        let taken = self
            .ocids
            .all(ctx, &EXPORT, None)
            .iter()
            .any(|e| e["exportSetId"] == set["id"] && e["path"] == body["path"]);
        if taken {
            return Err(conflict(format!("The export set already exports {path}")));
        }
        let mut b = members(body, &KNOWN);
        b.insert(
            "exportOptions".into(),
            export_options(&body["exportOptions"])?,
        );
        b.insert("isIdmapGroupsForSysAuth".into(), json!(false));
        // Exports are listed by the compartment of their export set.
        b.insert("compartmentId".into(), set["compartmentId"].clone());
        self.ocids.create(ctx, &EXPORT, b)
    }

    fn create_snapshot(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        const KNOWN: [&str; 5] = [
            "fileSystemId",
            "name",
            "expirationTime",
            "freeformTags",
            "definedTags",
        ];
        only(body, &KNOWN)?;
        required(body, &["fileSystemId", "name"])?;
        let fs = self.live(ctx, &FILE_SYSTEM, text(body, "fileSystemId"))?;
        let taken = self
            .ocids
            .all(ctx, &SNAPSHOT, None)
            .iter()
            .any(|s| s["fileSystemId"] == fs["id"] && s["name"] == body["name"]);
        if taken {
            return Err(conflict(
                "The file system already has a snapshot of that name",
            ));
        }
        let mut b = members(body, &KNOWN);
        b.insert("compartmentId".into(), fs["compartmentId"].clone());
        b.insert("snapshotType".into(), json!("USER"));
        b.insert("snapshotTime".into(), json!(self.ocids.now()));
        b.insert("isCloneSource".into(), json!(false));
        b.insert("lifecycleDetails".into(), json!(""));
        self.ocids.create(ctx, &SNAPSHOT, b)
    }

    /// A resource that has not been deleted.
    fn live(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        let found = self.ocids.get(ctx, kind, id)?;
        match found["lifecycleState"] == "DELETED" {
            true => Err(ocid::not_found(kind.noun, id)),
            false => Ok(found),
        }
    }

    fn update(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        body: &Value,
        allowed: &[&str],
    ) -> Result<Value, CloudError> {
        only(body, allowed)?;
        self.live(ctx, kind, id)?;
        let mut patch = Value::Object(members(body, allowed));
        if let Some(sent) = patch.get("exportOptions").cloned() {
            patch["exportOptions"] = export_options(&sent)?;
        }
        self.ocids.update(ctx, kind, id, &patch)
    }

    /// Deletes a resource and what goes with it.
    fn delete(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<(), CloudError> {
        let found = self.live(ctx, kind, id)?;
        let with = |of: &Kind, field: &str, value: &Value| -> Vec<String> {
            self.ocids
                .all(ctx, of, None)
                .iter()
                .filter(|r| r[field] == *value)
                .map(|r| text(r, "id").to_string())
                .collect()
        };
        match kind.noun {
            "FileSystem" => {
                self.ocids
                    .refuse_children(ctx, &EXPORT, "fileSystemId", id)?;
                for snapshot in with(&SNAPSHOT, "fileSystemId", &found["id"]) {
                    self.ocids.delete(ctx, &SNAPSHOT, &snapshot)?;
                }
            }
            "MountTarget" => {
                for export in with(&EXPORT, "exportSetId", &found["exportSetId"]) {
                    self.ocids.delete(ctx, &EXPORT, &export)?;
                }
                self.ocids
                    .delete(ctx, &EXPORT_SET, text(&found, "exportSetId"))?;
            }
            _ => {}
        }
        self.ocids.delete(ctx, kind, id)?;
        Ok(())
    }

    fn list(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        input: &OpInput,
        needed: &[&str],
    ) -> Result<OpOutput, CloudError> {
        if let Some(k) = needed.iter().find(|k| input.query(k).is_none()) {
            return Err(invalid(format!("{k} is required")));
        }
        let mut found = self.ocids.list(ctx, kind, input);
        if input.query("sortOrder") == Some("DESC") {
            found.reverse();
        }
        let number = |name: &str| match input.query(name) {
            Some(v) => v
                .parse::<usize>()
                .map(Some)
                .map_err(|_| invalid(format!("{name} must be a number"))),
            None => Ok(None),
        };
        let start = number("page")?.unwrap_or(0).min(found.len());
        let limit = number("limit")?.filter(|n| *n > 0).unwrap_or(100);
        let end = start.saturating_add(limit).min(found.len());
        let out = OpOutput::json(Value::Array(found[start..end].to_vec()));
        Ok(match end < found.len() {
            true => out.with_header("opc-next-page", end.to_string()),
            false => out,
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Files {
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
        let b = &input.body;
        let id = |k: &Kind| input.param(k.param).unwrap_or_default();
        let _guard = lock();
        let json = |v: Value| Ok(OpOutput::json(v));
        let gone = |kind: &Kind| {
            self.delete(ctx, kind, id(kind))
                .map(|()| OpOutput::empty(204))
        };
        let moved = |kind: &Kind| -> Result<OpOutput, CloudError> {
            required(b, &["compartmentId"])?;
            let found = self.live(ctx, kind, id(kind))?;
            let to = text(b, "compartmentId");
            self.ocids.change_compartment(ctx, kind, id(kind), to)?;
            // A mount target's export set and a file system's snapshots go with it.
            let with: Vec<(&Kind, Value)> = match kind.noun {
                "MountTarget" => vec![(&EXPORT_SET, found["exportSetId"].clone())],
                _ => self
                    .ocids
                    .all(ctx, &SNAPSHOT, None)
                    .into_iter()
                    .filter(|s| s["fileSystemId"] == found["id"])
                    .map(|s| (&SNAPSHOT, s["id"].clone()))
                    .collect(),
            };
            for (kind, other) in with {
                let other = other.as_str().unwrap_or_default();
                self.ocids.change_compartment(ctx, kind, other, to)?;
            }
            Ok(OpOutput::empty(200))
        };
        let named = |k: &Kind| self.ocids.get(ctx, k, id(k));
        match meta.name {
            "CreateFileSystem" => json(self.create_file_system(ctx, b)?),
            "CreateMountTarget" => json(self.create_mount_target(ctx, b)?),
            "CreateExport" => json(self.create_export(ctx, b)?),
            "CreateSnapshot" => json(self.create_snapshot(ctx, b)?),
            "GetFileSystem" => json(named(&FILE_SYSTEM)?),
            "GetMountTarget" => json(named(&MOUNT_TARGET)?),
            "GetExportSet" => json(named(&EXPORT_SET)?),
            "GetExport" => json(named(&EXPORT)?),
            "GetSnapshot" => json(named(&SNAPSHOT)?),
            "ListFileSystems" => self.list(
                ctx,
                &FILE_SYSTEM,
                &input,
                &["compartmentId", "availabilityDomain"],
            ),
            "ListMountTargets" => self.list(
                ctx,
                &MOUNT_TARGET,
                &input,
                &["compartmentId", "availabilityDomain"],
            ),
            "ListExportSets" => self.list(
                ctx,
                &EXPORT_SET,
                &input,
                &["compartmentId", "availabilityDomain"],
            ),
            "ListExports" => self.list(ctx, &EXPORT, &input, &[]),
            "ListSnapshots" => self.list(ctx, &SNAPSHOT, &input, &[]),
            "UpdateFileSystem" => json(self.update(
                ctx,
                &FILE_SYSTEM,
                id(&FILE_SYSTEM),
                b,
                &["displayName", TAGS[0], TAGS[1]],
            )?),
            "UpdateMountTarget" => json(self.update(
                ctx,
                &MOUNT_TARGET,
                id(&MOUNT_TARGET),
                b,
                &["displayName", "nsgIds", TAGS[0], TAGS[1]],
            )?),
            "UpdateExportSet" => json(self.update(
                ctx,
                &EXPORT_SET,
                id(&EXPORT_SET),
                b,
                &["displayName", "maxFsStatBytes", "maxFsStatFiles"],
            )?),
            "UpdateExport" => {
                json(self.update(ctx, &EXPORT, id(&EXPORT), b, &["exportOptions"])?)
            }
            "UpdateSnapshot" => json(self.update(
                ctx,
                &SNAPSHOT,
                id(&SNAPSHOT),
                b,
                &["expirationTime", TAGS[0], TAGS[1]],
            )?),
            "DeleteFileSystem" => gone(&FILE_SYSTEM),
            "DeleteMountTarget" => gone(&MOUNT_TARGET),
            "DeleteExport" => gone(&EXPORT),
            "DeleteSnapshot" => gone(&SNAPSHOT),
            "ChangeFileSystemCompartment" => moved(&FILE_SYSTEM),
            "ChangeMountTargetCompartment" => moved(&MOUNT_TARGET),
            name => Err(CloudError::not_implemented("filestorage", name)),
        }
    }
}
