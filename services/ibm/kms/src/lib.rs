#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod policies;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_engine_kms::{KeySpec, KmsEngine, KmsError};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static KEY: Kind = Kind::new("kms.key", "Key");
static RING: Kind = Kind::new("kms.key_ring", "Key ring");

const KEY_TYPE: &str = "application/vnd.ibm.kms.key+json";
const RING_TYPE: &str = "application/vnd.ibm.kms.key_ring+json";
const ACTIVE: u64 = 1;
const DESTROYED: u64 = 5;

/// Key Protect. Root keys' material is a kms engine key (`ibm/<instance>/<key id>`) whose
/// versions carry their key version ids; standard keys keep their payload on the record.
pub struct Kms {
    records: Records,
    keys: KmsEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Kms {
        records: Records::new(host),
        keys: KmsEngine::new(host),
    })
}

fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn collection(ty: &str, items: Vec<Value>) -> Value {
    json!({"metadata": {"collectionType": ty, "collectionTotal": items.len()}, "resources": items})
}

fn material(guid: &str, id: &str) -> String {
    format!("ibm/{guid}/{id}")
}

fn engine_error(e: KmsError) -> CloudError {
    match e {
        KmsError::InvalidCiphertext => {
            records::invalid("The ciphertext was not wrapped with this key")
                .with_code("UNPROCESSABLE_CIPHERTEXT_ERR")
        }
        KmsError::NotEnabled(_) => {
            conflict("The key version is not active").with_code("KEY_ACTION_INVALID_STATE_ERR")
        }
        KmsError::InvalidInput(m) => bad(m).with_code("INVALID_PAYLOAD_ERR"),
        other => CloudError::internal(format!("{other:?}")),
    }
}

/// The `aad` strings as additional authenticated data.
fn aad(body: &Value) -> Vec<u8> {
    match body["aad"].as_array() {
        Some(a) if !a.is_empty() => serde_json::to_vec(a).unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn b64_field(body: &Value, field: &str) -> Result<Option<Vec<u8>>, CloudError> {
    match body[field].as_str() {
        None => Ok(None),
        Some(s) => B64
            .decode(s)
            .map(Some)
            .map_err(|_| bad(format!("{field} must be base64")).with_code("INVALID_FIELD_ERR")),
    }
}

fn bad(msg: impl Into<String>) -> CloudError {
    records::invalid(msg).with_code("BAD_BODY_ERR")
}

/// A key as the API returns it, without MCLE's own fields.
fn view(k: &Value) -> Value {
    let mut k = k.clone();
    if let Some(m) = k.as_object_mut() {
        m.retain(|f, _| !f.starts_with('_'));
    }
    k
}

struct Req<'a> {
    ctx: &'a RequestContext,
    input: &'a OpInput,
    instance: Value,
}

impl Req<'_> {
    fn guid(&self) -> &str {
        self.instance["guid"].as_str().unwrap_or_default()
    }
}

impl Kms {
    fn rings(&self, r: &Req) -> Vec<Value> {
        let mut rings = vec![
            json!({"id": "default", "creationDate": r.instance["created_at"], "createdBy": r.instance["created_by"]}),
        ];
        rings.extend(self.records.children(r.ctx, &RING, "/_instance", r.guid()));
        rings
    }

    fn keys(&self, r: &Req) -> Vec<Value> {
        self.records.children(r.ctx, &KEY, "/_instance", r.guid())
    }

    /// Key `id` (or alias) of the request's instance.
    fn key(&self, r: &Req, id: &str) -> Result<Value, CloudError> {
        self.keys(r)
            .into_iter()
            .find(|k| {
                k["id"] == id
                    || k["aliases"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x == id))
            })
            .ok_or_else(|| not_found("Key", id).with_code("KEY_NOT_FOUND_ERR"))
    }

    /// `{id, creationDate}` of an engine version (the primary by default).
    fn version_of(&self, r: &Req, mat: &str, id: Option<&str>) -> Result<Value, CloudError> {
        let k = self
            .keys
            .get(&r.ctx.sandbox, mat)
            .ok_or_else(|| CloudError::internal("missing key material"))?;
        let v = k
            .version(id.unwrap_or(&k.primary))
            .ok_or_else(|| engine_error(KmsError::InvalidCiphertext))?;
        Ok(json!({"id": v.meta["uuid"], "creationDate": mcle_cloud_ibm::ts(v.created)}))
    }

    fn create_key(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let req = r.input.body["resources"]
            .get(0)
            .cloned()
            .ok_or_else(|| bad("resources must hold one key"))?;
        let name = req["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| bad("name is required"))?;
        if name.len() > 90 {
            return Err(bad("name must be at most 90 characters"));
        }
        let ring = header(r.input, "x-kms-key-ring")
            .unwrap_or("default")
            .to_string();
        if !self.rings(r).iter().any(|k| k["id"] == ring.as_str()) {
            return Err(not_found("Key ring", &ring).with_code("KEY_RING_NOT_FOUND_ERR"));
        }
        let extractable = req["extractable"].as_bool().unwrap_or(false);
        let imported = req["payload"].as_str().is_some_and(|p| !p.is_empty());
        if imported
            && B64
                .decode(req["payload"].as_str().unwrap_or_default())
                .is_err()
        {
            return Err(bad("payload must be base64").with_code("INVALID_PAYLOAD_ERR"));
        }
        let id = self.records.uuid();
        if !extractable {
            let payload = b64_field(&req, "payload")?.filter(|p| !p.is_empty());
            if payload.as_ref().is_some_and(|p| p.len() != 32) {
                return Err(
                    bad("Only 256-bit root keys can be imported into this emulator")
                        .with_code("INVALID_PAYLOAD_ERR"),
                );
            }
            let v = self
                .keys
                .create(
                    &r.ctx.sandbox,
                    &material(r.guid(), &id),
                    KeySpec::Symmetric,
                    payload,
                )
                .map_err(engine_error)?;
            self.keys
                .set_meta(
                    &r.ctx.sandbox,
                    &material(r.guid(), &id),
                    &v.id,
                    json!({"uuid": id}),
                )
                .map_err(engine_error)?;
        }
        let (account, _, _) = records::scope(r.ctx);
        let location = r.instance["region_id"].as_str().unwrap_or("us-south");
        let now = self.records.now();
        let mut key = json!({
            "id": id, "name": name, "type": KEY_TYPE, "aliases": [], "keyRingID": ring,
            "description": req["description"].as_str().unwrap_or_default(),
            "algorithmType": "AES", "algorithmBitSize": 256, "algorithmMode": "CBC_PAD",
            "createdBy": r.ctx.principal.id, "creationDate": now, "lastUpdateDate": now,
            "extractable": extractable, "imported": imported, "state": ACTIVE, "deleted": false,
            "crn": format!("crn:v1:bluemix:public:kms:{location}:a/{account}:{}:key:{id}", r.guid()),
            "keyVersion": {"id": id, "creationDate": now},
            "dualAuthDelete": {"enabled": false},
            "_instance": r.guid(),
        });
        if extractable {
            key["_material"] = if imported {
                req["payload"].clone()
            } else {
                json!(B64.encode(self.records.uuid()))
            };
        }
        if let Some(e) = req["expirationDate"].as_str() {
            key["expirationDate"] = json!(e);
        }
        if extractable {
            key["payload"] = key["_material"].clone();
        }
        self.records.create(r.ctx, &KEY, &id, key.clone())?;
        if let Some(m) = key.as_object_mut() {
            m.remove("payload");
        }
        Ok(OpOutput::json_status(
            201,
            collection(KEY_TYPE, vec![view(&key)]),
        ))
    }

    fn get_key(&self, r: &Req, id: &str, metadata: bool) -> Result<OpOutput, CloudError> {
        let mut k = self.key(r, id)?;
        if !metadata && k["extractable"] == true && k["state"] == ACTIVE {
            k["payload"] = k["_material"].clone();
        }
        if metadata {
            if let Some(m) = k.as_object_mut() {
                m.remove("payload");
            }
        }
        Ok(OpOutput::json(collection(KEY_TYPE, vec![view(&k)])))
    }

    fn delete_key(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let k = self.key(r, id)?;
        if k["state"] == DESTROYED {
            return Err(
                conflict(format!("Key {id} is already deleted")).with_code("KEY_DELETED_ERR")
            );
        }
        let now = self.records.now();
        let principal = r.ctx.principal.id.clone();
        let (k, ()) =
            self.records
                .modify(r.ctx, &KEY, k["id"].as_str().unwrap_or_default(), |k| {
                    k["state"] = json!(DESTROYED);
                    k["deleted"] = json!(true);
                    k["deletionDate"] = json!(now);
                    k["deletedBy"] = json!(principal);
                    k["lastUpdateDate"] = json!(now);
                    if let Some(m) = k.as_object_mut() {
                        m.remove("payload");
                    }
                    Ok(())
                })?;
        self.keys.delete(
            &r.ctx.sandbox,
            &material(r.guid(), k["id"].as_str().unwrap_or_default()),
        );
        let prefer = header(r.input, "prefer").unwrap_or_default();
        Ok(if prefer.contains("representation") {
            OpOutput::json(collection(KEY_TYPE, vec![view(&k)]))
        } else {
            OpOutput::empty(204)
        })
    }

    fn patch_key(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let k = self.key(r, id)?;
        let ring = r.input.body["keyRingID"].as_str().map(str::to_string);
        if let Some(ring) = &ring {
            if !self.rings(r).iter().any(|x| x["id"] == ring.as_str()) {
                return Err(not_found("Key ring", ring).with_code("KEY_RING_NOT_FOUND_ERR"));
            }
        }
        let now = self.records.now();
        let (k, ()) =
            self.records
                .modify(r.ctx, &KEY, k["id"].as_str().unwrap_or_default(), |k| {
                    if let Some(ring) = ring {
                        k["keyRingID"] = json!(ring);
                    }
                    k["lastUpdateDate"] = json!(now);
                    Ok(())
                })?;
        Ok(OpOutput::json(collection(KEY_TYPE, vec![view(&k)])))
    }

    /// `wrap`, `unwrap`, `rewrap`, `rotate`, `enable` and `disable`.
    fn action(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let action = r
            .input
            .param("action")
            .or_else(|| r.input.query("action"))
            .unwrap_or_default();
        let k = self.key(r, id)?;
        let kid = k["id"].as_str().unwrap_or_default().to_string();
        if k["state"] != ACTIVE && action != "enable" {
            return Err(conflict(format!("Key {id} is not active"))
                .with_code("KEY_ACTION_INVALID_STATE_ERR"));
        }
        let body = &r.input.body;
        match action {
            "wrap" | "unwrap" | "rewrap" | "rotate" if k["extractable"] == true => {
                Err(bad("Standard keys cannot be used for key actions")
                    .with_code("KEY_ACTION_INVALID_ERR"))
            }
            "wrap" => {
                let sb = &r.ctx.sandbox;
                let mat = material(r.guid(), &kid);
                let given = b64_field(body, "plaintext")?;
                let plain = match &given {
                    Some(p) => p.clone(),
                    None => self.keys.random(32).map_err(engine_error)?,
                };
                let ct = self
                    .keys
                    .encrypt(sb, &mat, None, &plain, &aad(body))
                    .map_err(engine_error)?;
                let mut out = json!({"ciphertext": B64.encode(ct), "keyVersion": self.version_of(r, &mat, None)?});
                if given.is_none() {
                    out["plaintext"] = json!(B64.encode(plain));
                }
                Ok(OpOutput::json(out))
            }
            "unwrap" | "rewrap" => {
                let sb = &r.ctx.sandbox;
                let mat = material(r.guid(), &kid);
                let ct = b64_field(body, "ciphertext")?.unwrap_or_default();
                let owner = KmsEngine::ciphertext_key(&ct)
                    .filter(|(m, _, _)| *m == mat)
                    .ok_or_else(|| engine_error(KmsError::InvalidCiphertext))?;
                let d = self
                    .keys
                    .decrypt(sb, &ct, &aad(body))
                    .map_err(engine_error)?;
                let used = self.version_of(r, &mat, Some(&owner.1))?;
                if action == "unwrap" {
                    return Ok(OpOutput::json(
                        json!({"plaintext": B64.encode(d.plaintext), "keyVersion": used}),
                    ));
                }
                let new = self
                    .keys
                    .encrypt(sb, &mat, None, &d.plaintext, &aad(body))
                    .map_err(engine_error)?;
                let latest = self.version_of(r, &mat, None)?;
                Ok(OpOutput::json(json!({
                    "ciphertext": B64.encode(new),
                    "keyVersion": latest,
                    "rewrappedKeyVersion": latest,
                })))
            }
            "rotate" => {
                let sb = &r.ctx.sandbox;
                let mat = material(r.guid(), &kid);
                let payload = b64_field(body, "payload")?;
                if k["imported"] == true && payload.is_none() {
                    return Err(bad("A payload is required to rotate an imported key")
                        .with_code("MISSING_PAYLOAD_ERR"));
                }
                if k["imported"] != true && payload.is_some() {
                    return Err(bad("A payload cannot be given to rotate a generated key")
                        .with_code("INVALID_PAYLOAD_ERR"));
                }
                let v = self
                    .keys
                    .add_version(sb, &mat, payload, true)
                    .map_err(engine_error)?;
                let uuid = self.records.uuid();
                self.keys
                    .set_meta(sb, &mat, &v.id, json!({"uuid": uuid}))
                    .map_err(engine_error)?;
                let now = self.records.now();
                self.records.modify(r.ctx, &KEY, &kid, |k| {
                    k["lastRotateDate"] = json!(now);
                    k["lastUpdateDate"] = json!(now);
                    k["keyVersion"] = json!({"id": uuid, "creationDate": now});
                    Ok(())
                })?;
                Ok(OpOutput::empty(204))
            }
            "enable" | "disable" => {
                let state = if action == "enable" { ACTIVE } else { 2 };
                self.records.modify(r.ctx, &KEY, &kid, |k| {
                    k["state"] = json!(state);
                    Ok(())
                })?;
                Ok(OpOutput::empty(204))
            }
            _ => Err(bad(format!("unknown action {action}")).with_code("INVALID_QUERY_PARAM_ERR")),
        }
    }

    fn create_ring(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let ok = (2..=100).contains(&id.len())
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !ok {
            return Err(bad("key ring id must be 2-100 letters, digits or hyphens")
                .with_code("INVALID_PATH_PARAM_ERR"));
        }
        if self.rings(r).iter().any(|k| k["id"] == id) {
            return Err(conflict(format!("Key ring {id} already exists"))
                .with_code("KEY_RING_CONFLICT_ERR"));
        }
        let ring = json!({"id": id, "creationDate": self.records.now(), "createdBy": r.ctx.principal.id, "_instance": r.guid()});
        self.records
            .create(r.ctx, &RING, &format!("{}/{id}", r.guid()), ring)?;
        Ok(OpOutput::empty(201))
    }

    fn delete_ring(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        if id == "default" {
            return Err(conflict("The default key ring cannot be deleted")
                .with_code("KEY_RING_DEFAULT_ERR"));
        }
        let force = r.input.query("force") == Some("true");
        let keys: Vec<Value> = self
            .keys(r)
            .into_iter()
            .filter(|k| k["keyRingID"] == id)
            .collect();
        if keys.iter().any(|k| k["state"] != DESTROYED) || (!force && !keys.is_empty()) {
            return Err(conflict(format!("Key ring {id} still has keys"))
                .with_code("KEY_RING_NOT_EMPTY_ERR"));
        }
        self.records
            .delete(r.ctx, &RING, &format!("{}/{id}", r.guid()))
            .map_err(|_| not_found("Key ring", id).with_code("KEY_RING_NOT_FOUND_ERR"))?;
        for k in keys {
            self.records
                .modify(r.ctx, &KEY, k["id"].as_str().unwrap_or_default(), |k| {
                    k["keyRingID"] = json!("default");
                    Ok(())
                })?;
        }
        Ok(OpOutput::empty(204))
    }

    fn handle(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let id = r.input.param("id").unwrap_or_default().to_string();
        match op {
            "create_key" => self.create_key(r),
            "list_keys" => {
                let state: Vec<u64> = r
                    .input
                    .query("state")
                    .filter(|s| !s.is_empty())
                    .map_or_else(
                        || vec![0, 1, 2, 3],
                        |s| s.split(',').filter_map(|x| x.parse().ok()).collect(),
                    );
                let keys = self
                    .keys(r)
                    .into_iter()
                    .filter(|k| state.contains(&k["state"].as_u64().unwrap_or(0)))
                    .map(|k| {
                        let mut v = view(&k);
                        if let Some(m) = v.as_object_mut() {
                            m.remove("payload");
                        }
                        v
                    })
                    .collect();
                Ok(OpOutput::json(collection(KEY_TYPE, keys)))
            }
            "get_key" => self.get_key(r, &id, false),
            "get_key_metadata" => self.get_key(r, &id, true),
            "patch_key" => self.patch_key(r, &id),
            "delete_key" => self.delete_key(r, &id),
            "key_action" => self.action(r, &id),
            "list_key_registrations" => {
                self.key(r, &id)?;
                Ok(OpOutput::json(collection(
                    "application/vnd.ibm.kms.registration+json",
                    vec![],
                )))
            }
            "create_key_alias" | "delete_key_alias" => self.alias(r, &id, op),
            "get_policy" | "put_policy" => self.key_policy(r, &id, op),
            "get_instance_policy" | "put_instance_policy" => self.instance_policy(r, op),
            "list_key_rings" => {
                let rings = self.rings(r).iter().map(view).collect();
                Ok(OpOutput::json(collection(RING_TYPE, rings)))
            }
            "create_key_ring" => {
                self.create_ring(r, r.input.param("key_ring_id").unwrap_or_default())
            }
            "delete_key_ring" => {
                self.delete_ring(r, r.input.param("key_ring_id").unwrap_or_default())
            }
            _ => Err(CloudError::not_implemented("kms", op)),
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
// Making a key can take a while: waiting for this one leaves the worker free.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[async_trait::async_trait]
impl ServiceFacade for Kms {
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
        let _turn = TURN.lock().await;
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let guid = header(&input, "bluemix-instance").ok_or_else(|| {
            bad("The bluemix-instance header is required").with_code("BAD_HEADER_ERR")
        })?;
        let instance = self.records.instance(ctx, "kms", guid).ok_or_else(|| {
            not_found("Key Protect instance", guid).with_code("INSTANCE_NOT_FOUND_ERR")
        })?;
        let r = Req {
            ctx,
            input: &input,
            instance,
        };
        self.handle(&r, meta.name)
    }
}
