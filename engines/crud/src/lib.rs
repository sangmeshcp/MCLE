#![forbid(unsafe_code)]

use mcle_sdk::crud::CrudResult;
use mcle_sdk::{
    CloudError, CloudEvent, CrudRecord, CrudResource, CrudShaper, CrudTarget, CrudVerb, Engine,
    Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable, SandboxId, ServiceFacade,
    ServiceManifest, Store,
};
use serde_json::Value;
use std::sync::Arc;

mod locks;
pub use locks::RecordGuard;
use locks::RecordLocks;

pub const NS: &str = "crud";

#[derive(Clone)]
pub struct CrudEngine {
    store: Store<CrudRecord>,
    host: Host,
    locks: Arc<RecordLocks>,
}

/// Carries the difference between `read` and `new` over to `target`.
fn apply_changes(target: &mut Value, read: &Value, new: Value) {
    if *read == new {
        return;
    }
    match (target.as_object_mut(), read.as_object(), new) {
        (Some(target), Some(read), Value::Object(mut new)) => {
            for k in read.keys() {
                if !new.contains_key(k) {
                    target.remove(k);
                }
            }
            for (k, v) in std::mem::take(&mut new) {
                match (target.get_mut(&k), read.get(&k)) {
                    (Some(t), Some(r)) => apply_changes(t, r, v),
                    (_, Some(r)) if *r == v => {}
                    _ => {
                        target.insert(k, v);
                    }
                }
            }
        }
        (_, _, new) => *target = new,
    }
}

fn key(resource_type: &str, id: &str) -> String {
    format!("{resource_type}|{id}")
}

impl CrudEngine {
    pub fn new(host: &Host) -> Self {
        CrudEngine {
            store: Store::new(host.state.clone(), NS),
            host: host.clone(),
            locks: host.extension(RecordLocks::default),
        }
    }

    /// Holds one record, against every engine of the same instance, until the guard is dropped.
    /// Take it around any read of a record that decides what is written back. The same thread
    /// may take it again. Do not call another service, or wait, while holding it.
    pub fn lock(&self, sb: &SandboxId, ty: &str, id: &str) -> RecordGuard {
        self.locks.lock(sb, key(ty, id))
    }

    /// Reads, changes and writes one record as one step. `None` if there is no such record.
    pub fn update<E: From<CloudError>>(
        &self,
        sb: &SandboxId,
        ty: &str,
        id: &str,
        change: impl FnOnce(&CrudRecord) -> Result<Value, E>,
    ) -> Result<Option<CrudRecord>, E> {
        let _record = self.lock(sb, ty, id);
        let Some(rec) = self.get(sb, ty, id) else {
            return Ok(None);
        };
        let body = change(&rec)?;
        Ok(Some(self.replace(sb, rec, body)?))
    }

    /// `replace` for a writer that could not hold the record since it read `read`, because it
    /// waited for something: only what it changed is applied to the record as it is now.
    /// Arrays count as one value. Not found if the record was deleted meanwhile.
    pub fn rewrite(
        &self,
        sb: &SandboxId,
        read: CrudRecord,
        body: Value,
    ) -> Result<CrudRecord, CloudError> {
        self.update(sb, &read.resource_type, &read.id, |now| {
            let mut merged = now.body.clone();
            apply_changes(&mut merged, &read.body, body);
            Ok::<_, CloudError>(merged)
        })?
        .ok_or_else(|| CloudError::not_found("the resource was deleted during the change"))
    }

    pub fn get(&self, sb: &SandboxId, ty: &str, id: &str) -> Option<CrudRecord> {
        self.store.get(sb, &key(ty, id))
    }

    pub fn create(
        &self,
        sb: &SandboxId,
        ty: &str,
        t: &CrudTarget,
        body: Value,
    ) -> Result<Option<CrudRecord>, CloudError> {
        let now = self.host.clock.now();
        let rec = CrudRecord {
            id: t.id.clone(),
            name: t.name.clone(),
            resource_type: ty.to_string(),
            parent: t.parent.clone(),
            body,
            created: now,
            updated: now,
            generation: 1,
        };
        Ok(self
            .store
            .insert_new(sb, &key(ty, &t.id), &rec)?
            .then_some(rec))
    }

    pub fn replace(
        &self,
        sb: &SandboxId,
        mut rec: CrudRecord,
        body: Value,
    ) -> Result<CrudRecord, CloudError> {
        rec.body = body;
        rec.updated = self.host.clock.now();
        rec.generation += 1;
        let _record = self.lock(sb, &rec.resource_type, &rec.id);
        self.store
            .put(sb, &key(&rec.resource_type, &rec.id), &rec)?;
        Ok(rec)
    }

    pub fn delete(&self, sb: &SandboxId, ty: &str, id: &str) -> Option<CrudRecord> {
        // Waits for an update in progress, which would otherwise write the record back.
        let _record = self.lock(sb, ty, id);
        self.store.delete(sb, &key(ty, id))
    }

    pub fn list(&self, sb: &SandboxId, ty: &str, parent_prefix: &str) -> Vec<CrudRecord> {
        self.store
            .list(sb, &format!("{ty}|"))
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| r.parent.starts_with(parent_prefix))
            .collect()
    }

    pub fn list_all_with_id_prefix(&self, sb: &SandboxId, prefix: &str) -> Vec<CrudRecord> {
        self.store
            .list(sb, "")
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| r.id.starts_with(prefix))
            .collect()
    }
}

impl Engine for CrudEngine {
    fn name(&self) -> &'static str {
        "crud"
    }
}

pub struct NoShaper;

impl CrudShaper for NoShaper {
    fn target(
        &self,
        ctx: &RequestContext,
        _r: &CrudResource,
        _v: CrudVerb,
        _i: &OpInput,
    ) -> Result<CrudTarget, CloudError> {
        Err(CloudError::not_implemented(&ctx.service, &ctx.op))
    }
    fn create_body(
        &self,
        ctx: &RequestContext,
        _r: &CrudResource,
        _t: &CrudTarget,
        _i: &OpInput,
    ) -> Result<Value, CloudError> {
        Err(CloudError::not_implemented(&ctx.service, &ctx.op))
    }
    fn render(
        &self,
        ctx: &RequestContext,
        _r: &CrudResource,
        _v: CrudVerb,
        _res: CrudResult<'_>,
    ) -> Result<OpOutput, CloudError> {
        Err(CloudError::not_implemented(&ctx.service, &ctx.op))
    }
}

pub struct GenericCrudFacade {
    manifest: &'static ServiceManifest,
    routes: &'static RouteTable,
    ops: &'static [OpMeta],
    resources: &'static [CrudResource],
    shaper: Arc<dyn CrudShaper>,
    engine: CrudEngine,
    host: Host,
}

impl GenericCrudFacade {
    pub fn new(
        host: &Host,
        manifest: &'static ServiceManifest,
        routes: &'static RouteTable,
        ops: &'static [OpMeta],
        resources: &'static [CrudResource],
        shaper: Arc<dyn CrudShaper>,
    ) -> Self {
        GenericCrudFacade {
            manifest,
            routes,
            ops,
            resources,
            shaper,
            engine: CrudEngine::new(host),
            host: host.clone(),
        }
    }

    pub fn engine(&self) -> &CrudEngine {
        &self.engine
    }

    pub async fn serve(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.serve_now(ctx, meta, input)
    }

    /// `serve` for a caller that holds a lock across it, which it cannot do across an await.
    pub fn serve_now(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let Some(binding) = meta.crud else {
            return Err(CloudError::not_implemented(self.manifest.name, meta.name));
        };
        let res = self
            .resources
            .iter()
            .find(|r| r.type_name == binding.resource)
            .ok_or_else(|| {
                CloudError::internal(format!("undeclared CRUD resource `{}`", binding.resource))
            })?;
        let sb = &ctx.sandbox;
        let ty = res.type_name;
        let sh = &self.shaper;
        let target = sh.target(ctx, res, binding.verb, &input)?;
        let out = match binding.verb {
            CrudVerb::Create => {
                let body = sh.create_body(ctx, res, &target, &input)?;
                let rec = self
                    .engine
                    .create(sb, ty, &target, body)?
                    .ok_or_else(|| sh.already_exists(res, &target))?;
                self.emit(ctx, meta, &rec);
                sh.render(
                    ctx,
                    res,
                    binding.verb,
                    CrudResult::One {
                        record: &rec,
                        created: true,
                    },
                )
            }
            CrudVerb::Upsert => {
                let record = self.engine.lock(sb, ty, &target.id);
                let (rec, created) = match self.engine.get(sb, ty, &target.id) {
                    Some(existing) => {
                        let body = sh.update_body(ctx, res, &existing, &input)?;
                        (self.engine.replace(sb, existing, body)?, false)
                    }
                    None => {
                        let body = sh.create_body(ctx, res, &target, &input)?;
                        match self.engine.create(sb, ty, &target, body)? {
                            Some(r) => (r, true),
                            None => return Err(CloudError::conflict("concurrent create")),
                        }
                    }
                };
                drop(record);
                self.emit(ctx, meta, &rec);
                sh.render(
                    ctx,
                    res,
                    binding.verb,
                    CrudResult::One {
                        record: &rec,
                        created,
                    },
                )
            }
            CrudVerb::Read => {
                let rec = self
                    .engine
                    .get(sb, ty, &target.id)
                    .ok_or_else(|| sh.not_found(res, &target))?;
                sh.render(
                    ctx,
                    res,
                    binding.verb,
                    CrudResult::One {
                        record: &rec,
                        created: false,
                    },
                )
            }
            CrudVerb::Update => {
                let rec = self
                    .engine
                    .update(sb, ty, &target.id, |existing| {
                        sh.update_body(ctx, res, existing, &input)
                    })?
                    .ok_or_else(|| sh.not_found(res, &target))?;
                self.emit(ctx, meta, &rec);
                sh.render(
                    ctx,
                    res,
                    binding.verb,
                    CrudResult::One {
                        record: &rec,
                        created: false,
                    },
                )
            }
            CrudVerb::Delete => {
                let rec = self
                    .engine
                    .delete(sb, ty, &target.id)
                    .ok_or_else(|| sh.not_found(res, &target))?;
                self.emit(ctx, meta, &rec);
                sh.render(ctx, res, binding.verb, CrudResult::Deleted(&rec))
            }
            CrudVerb::List => {
                let recs = self.engine.list(sb, ty, &target.parent);
                sh.render(ctx, res, binding.verb, CrudResult::Many(&recs))
            }
        }?;
        Ok(out)
    }

    fn emit(&self, ctx: &RequestContext, meta: &OpMeta, rec: &CrudRecord) {
        for k in meta.emits {
            self.host.bus.publish(CloudEvent {
                id: self.host.ids.uuid().to_string(),
                source: rec.id.clone(),
                kind: k.0.to_string(),
                time: self.host.clock.now(),
                data: rec.body.clone(),
                sandbox: ctx.sandbox.clone(),
            });
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for GenericCrudFacade {
    fn manifest(&self) -> &'static ServiceManifest {
        self.manifest
    }
    fn routes(&self) -> &'static RouteTable {
        self.routes
    }
    fn ops(&self) -> &'static [OpMeta] {
        self.ops
    }
    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = self
            .ops
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.serve(ctx, meta, input).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use mcle_sdk::*;
    use serde_json::json;

    struct Plain;
    impl CrudShaper for Plain {
        fn target(
            &self,
            _c: &RequestContext,
            _r: &CrudResource,
            verb: CrudVerb,
            i: &OpInput,
        ) -> Result<CrudTarget, CloudError> {
            let name = i.lookup("name").unwrap_or_default();
            if verb != CrudVerb::List && name.is_empty() {
                return Err(CloudError::invalid("name required"));
            }
            Ok(CrudTarget {
                id: format!("p/{name}"),
                name,
                parent: "p".into(),
            })
        }
        fn create_body(
            &self,
            _c: &RequestContext,
            _r: &CrudResource,
            _t: &CrudTarget,
            i: &OpInput,
        ) -> Result<Value, CloudError> {
            Ok(i.body.clone())
        }
        fn render(
            &self,
            _c: &RequestContext,
            _r: &CrudResource,
            _v: CrudVerb,
            r: CrudResult<'_>,
        ) -> Result<OpOutput, CloudError> {
            Ok(match r {
                CrudResult::One { record, created } => {
                    OpOutput::json_status(if created { 201 } else { 200 }, record.body.clone())
                }
                CrudResult::Many(rs) => {
                    OpOutput::json(json!(rs.iter().map(|r| r.name.clone()).collect::<Vec<_>>()))
                }
                CrudResult::Deleted(_) => OpOutput::empty(204),
            })
        }
    }

    const fn op(name: &'static str, verb: CrudVerb) -> OpMeta {
        OpMeta {
            name,
            iam_action: IamAction("x:y"),
            resource: ResourceExtractor::Scope,
            level: FidelityLevel::L1,
            lro: LroBehavior::None,
            emits: &[],
            idempotency: Idempotency::None,
            plane: Plane::Control,
            crud: Some(CrudBinding {
                resource: "thing",
                verb,
            }),
            permissions: &[],
        }
    }

    static OPS: [OpMeta; 6] = [
        op("Create", CrudVerb::Create),
        op("Get", CrudVerb::Read),
        op("Update", CrudVerb::Update),
        op("Delete", CrudVerb::Delete),
        op("List", CrudVerb::List),
        OpMeta {
            crud: None,
            ..op("Fancy", CrudVerb::Read)
        },
    ];
    static ROUTES: RouteTable = RouteTable {
        case_insensitive: false,
        routes: &[],
    };
    static RES: [CrudResource; 1] = [CrudResource {
        type_name: "thing",
        hints: &[],
    }];
    static MANIFEST: ServiceManifest = ServiceManifest {
        cloud: CloudId::ext("test"),
        name: "things",
        display: "Things",
        tier: Tier::T2,
        engines: &["crud"],
        protocol: "plain",
        signing_name: "",
    };

    fn ctx() -> RequestContext {
        RequestContext {
            request_id: "r".into(),
            sandbox: SandboxId::default(),
            cloud: CloudId::ext("test"),
            service: "things".into(),
            op: String::new(),
            principal: Principal::anonymous(),
            scope: Scope::Ext {
                cloud: CloudId::ext("test"),
                parts: vec![],
            },
            public_base_url: String::new(),
            protocol: String::new(),
            api_version: None,
        }
    }

    fn input(body: Value) -> OpInput {
        OpInput {
            body,
            ..Default::default()
        }
    }

    /// Appends the request's `v` to the record's list.
    struct Appends;
    impl CrudShaper for Appends {
        fn target(
            &self,
            c: &RequestContext,
            r: &CrudResource,
            verb: CrudVerb,
            i: &OpInput,
        ) -> Result<CrudTarget, CloudError> {
            Plain.target(c, r, verb, i)
        }
        fn create_body(
            &self,
            _c: &RequestContext,
            _r: &CrudResource,
            _t: &CrudTarget,
            _i: &OpInput,
        ) -> Result<Value, CloudError> {
            Ok(json!({"list": []}))
        }
        fn update_body(
            &self,
            _c: &RequestContext,
            _r: &CrudResource,
            existing: &CrudRecord,
            i: &OpInput,
        ) -> Result<Value, CloudError> {
            let mut body = existing.body.clone();
            std::thread::sleep(std::time::Duration::from_millis(2));
            if let Some(list) = body["list"].as_array_mut() {
                list.push(i.body["v"].clone());
            }
            Ok(body)
        }
        fn render(
            &self,
            c: &RequestContext,
            r: &CrudResource,
            v: CrudVerb,
            res: CrudResult<'_>,
        ) -> Result<OpOutput, CloudError> {
            Plain.render(c, r, v, res)
        }
    }

    fn length(e: &CrudEngine, id: &str) -> Option<usize> {
        let rec = e.get(&SandboxId::default(), "thing", id)?;
        rec.body["list"].as_array().map(Vec::len)
    }

    #[test]
    fn concurrent_updates_are_all_kept() {
        let host = mcle_core::build_host(&Default::default()).unwrap();
        // Two facades over one store, as two services of a cloud are.
        let facades = [0, 1].map(|_| {
            GenericCrudFacade::new(&host, &MANIFEST, &ROUTES, &OPS, &RES, Arc::new(Appends))
        });
        let c = ctx();
        facades[0]
            .serve_now(&c, &OPS[0], input(json!({"name": "a"})))
            .unwrap();
        std::thread::scope(|s| {
            for n in 0..16 {
                let (f, c) = (&facades[n % 2], &c);
                s.spawn(move || {
                    let i = input(json!({"name": "a", "v": n}));
                    f.serve_now(c, &OPS[2], i).unwrap();
                });
            }
        });
        assert_eq!(length(facades[0].engine(), "p/a"), Some(16));
    }

    #[test]
    fn update_racing_delete_does_not_bring_the_record_back() {
        let host = mcle_core::build_host(&Default::default()).unwrap();
        let engine = CrudEngine::new(&host);
        let sb = SandboxId::default();
        let target = CrudTarget {
            id: "p/a".into(),
            name: "a".into(),
            parent: "p".into(),
        };
        engine
            .create(&sb, "thing", &target, json!({"list": []}))
            .unwrap();
        let (reading, read) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let other = CrudEngine::new(&host);
                other
                    .update::<CloudError>(&sb, "thing", "p/a", |r| {
                        reading.send(()).unwrap();
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        Ok(r.body.clone())
                    })
                    .unwrap();
            });
            read.recv().unwrap();
            assert!(engine.delete(&sb, "thing", "p/a").is_some());
        });
        assert!(engine.get(&sb, "thing", "p/a").is_none());
    }

    #[test]
    fn rewrite_keeps_what_others_wrote_meanwhile() {
        let host = mcle_core::build_host(&Default::default()).unwrap();
        let engine = CrudEngine::new(&host);
        let sb = SandboxId::default();
        let target = CrudTarget {
            id: "p/a".into(),
            name: "a".into(),
            parent: "p".into(),
        };
        let body = json!({"p": {"state": "new", "size": 1, "gone": 1}});
        let read = engine.create(&sb, "thing", &target, body).unwrap().unwrap();
        engine
            .update::<CloudError>(&sb, "thing", "p/a", |_| {
                Ok(json!({"p": {"state": "new", "size": 2, "gone": 1}, "tags": {"a": "b"}}))
            })
            .unwrap();
        let out = engine
            .rewrite(
                &sb,
                read.clone(),
                json!({"p": {"state": "ready", "size": 1}}),
            )
            .unwrap();
        assert_eq!(
            out.body,
            json!({"p": {"state": "ready", "size": 2}, "tags": {"a": "b"}})
        );
        engine.delete(&sb, "thing", "p/a");
        assert!(engine.rewrite(&sb, read, json!({})).is_err());
        assert!(engine.get(&sb, "thing", "p/a").is_none());
    }

    #[test]
    fn a_record_guard_may_be_taken_again() {
        let host = mcle_core::build_host(&Default::default()).unwrap();
        let engine = CrudEngine::new(&host);
        let sb = SandboxId::default();
        let _outer = engine.lock(&sb, "thing", "p/a");
        let _inner = engine.lock(&sb, "thing", "p/a");
        assert!(engine.delete(&sb, "thing", "p/a").is_none());
    }

    #[tokio::test]
    async fn generic_lifecycle() {
        let host = mcle_core::build_host(&Default::default()).unwrap();
        let f = GenericCrudFacade::new(&host, &MANIFEST, &ROUTES, &OPS, &RES, Arc::new(Plain));
        let c = ctx();
        let out = f
            .dispatch(&c, OpId(0), input(json!({"name": "a", "v": 1})))
            .await
            .unwrap();
        assert_eq!(out.status, 201);
        let err = f
            .dispatch(&c, OpId(0), input(json!({"name": "a"})))
            .await
            .unwrap_err();
        assert_eq!(err.http_status, 409);
        let out = f
            .dispatch(&c, OpId(2), input(json!({"name": "a", "v": 2})))
            .await
            .unwrap();
        assert_eq!(out.body, Body::Json(json!({"name": "a", "v": 2})));
        f.dispatch(&c, OpId(0), input(json!({"name": "b"})))
            .await
            .unwrap();
        let out = f.dispatch(&c, OpId(4), input(Value::Null)).await.unwrap();
        assert_eq!(out.body, Body::Json(json!(["a", "b"])));
        assert_eq!(
            f.dispatch(&c, OpId(3), input(json!({"name": "a"})))
                .await
                .unwrap()
                .status,
            204
        );
        assert_eq!(
            f.dispatch(&c, OpId(1), input(json!({"name": "a"})))
                .await
                .unwrap_err()
                .http_status,
            404
        );
        assert_eq!(
            f.dispatch(&c, OpId(5), input(json!({"name": "a"})))
                .await
                .unwrap_err()
                .http_status,
            501
        );
    }
}
