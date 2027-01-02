//! Policy stores, their schemas, policies and templates.

use crate::cedar::{parse, ActionScope, Effect, Policy, Scope, Target, Uid};
use crate::schema::Schema;
use crate::{invalid, missing, page, pick, text, Avp, Place};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

const MAX_STATEMENT: usize = 10_000;

fn validation_mode(settings: &Value) -> Result<&str, CloudError> {
    match text(&settings["mode"]) {
        mode @ ("OFF" | "STRICT") => Ok(mode),
        _ => Err(invalid("validationSettings.mode must be OFF or STRICT")),
    }
}

fn protection(v: &Value) -> Result<&str, CloudError> {
    match v.as_str().unwrap_or("DISABLED") {
        p @ ("ENABLED" | "DISABLED") => Ok(p),
        _ => Err(invalid("deletionProtection must be ENABLED or DISABLED")),
    }
}

fn tags(given: &Value, mut old: Map<String, Value>) -> Result<Value, CloudError> {
    for (k, v) in given.as_object().into_iter().flatten() {
        if k.is_empty() || k.len() > 128 || !v.as_str().is_some_and(|v| v.len() <= 256) {
            return Err(invalid(format!("Invalid tag {k}")));
        }
        old.insert(k.clone(), v.clone());
    }
    if old.len() > 50 {
        return Err(
            CloudError::invalid("A policy store can have at most 50 tags")
                .with_code("TooManyTagsException"),
        );
    }
    Ok(Value::Object(old))
}

fn identifier(uid: &Uid) -> Value {
    json!({"entityType": uid.ty, "entityId": uid.id})
}

pub(crate) fn uid(v: &Value) -> Result<Uid, CloudError> {
    let (ty, id) = (text(&v["entityType"]), v["entityId"].as_str());
    match (ty.is_empty(), id) {
        (false, Some(id)) => Ok(Uid {
            ty: ty.into(),
            id: id.into(),
        }),
        _ => Err(invalid("An entity needs an entityType and an entityId")),
    }
}

/// The one policy of `statement`.
fn one(statement: &str) -> Result<Policy, CloudError> {
    if statement.is_empty() || statement.len() > MAX_STATEMENT {
        return Err(invalid(format!(
            "A statement has 1 to {MAX_STATEMENT} characters"
        )));
    }
    let mut all = parse(statement).map_err(|e| invalid(format!("Invalid policy: {}", e.0)))?;
    match all.len() {
        1 => Ok(all.remove(0)),
        _ => Err(invalid("A statement holds exactly one policy")),
    }
}

fn effect(p: &Policy) -> &'static str {
    match p.effect {
        Effect::Permit => "Permit",
        Effect::Forbid => "Forbid",
    }
}

/// The parts of a policy that `GetPolicy` and `ListPolicies` report apart from its text.
fn summary(record: &mut Value, policy: &Policy) {
    record["effect"] = json!(effect(policy));
    for (member, scope) in [
        ("principal", &policy.principal),
        ("resource", &policy.resource),
    ] {
        if let Scope::Eq(Target::Entity(e)) | Scope::In(Target::Entity(e)) = scope {
            record[member] = identifier(e);
        }
    }
    let actions: Vec<&Uid> = match &policy.action {
        ActionScope::Any => Vec::new(),
        ActionScope::Eq(a) => vec![a],
        ActionScope::In(all) => all.iter().collect(),
    };
    if !actions.is_empty() {
        record["actions"] = actions
            .iter()
            .map(|a| json!({"actionType": a.ty, "actionId": a.id}))
            .collect();
    }
}

impl Avp {
    pub(crate) fn store(&self, place: &Place, id: &Value) -> Result<(String, Value), CloudError> {
        let id = text(id);
        let key = place.key(id);
        match self.stores.get(&place.sb, &key) {
            Some(s) => Ok((key, s)),
            None => Err(missing("Policy store", id)),
        }
    }

    pub(crate) fn schema(&self, store: &Value) -> Result<Option<Schema>, CloudError> {
        store["_schema"].as_str().map(Schema::parse).transpose()
    }

    /// A statement a store takes: in the supported subset, and under `STRICT` naming only what
    /// the schema has.
    fn accepted(&self, store: &Value, statement: &str) -> Result<Policy, CloudError> {
        let policy = one(statement)?;
        if store["validationSettings"]["mode"] == "STRICT" {
            match self.schema(store)? {
                Some(schema) => schema.check(&policy)?,
                None => return Err(invalid("A STRICT policy store needs a schema first")),
            }
        }
        Ok(policy)
    }

    pub(crate) fn create_store(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let mode = validation_mode(&b["validationSettings"])?;
        if !b["encryptionSettings"].is_null() && b["encryptionSettings"]["default"].is_null() {
            return Err(invalid("MCLE does not encrypt with a KMS key"));
        }
        let protected = protection(&b["deletionProtection"])?;
        let tags = tags(&b["tags"], Map::new())?;
        let _guard = self.lock();
        let token = text(&b["clientToken"]);
        let mut request = b.clone();
        if let Some(r) = request.as_object_mut() {
            r.remove("clientToken");
        }
        let existing = self
            .stores
            .list(&place.sb, &place.key(""))
            .into_iter()
            .find(|(_, s)| !token.is_empty() && s["_token"] == token);
        let record = match existing {
            Some((_, s)) if s["_request"] == request => s,
            Some(_) => {
                return Err(CloudError::new(
                    ErrorKind::Conflict,
                    "The clientToken was used with other parameters",
                )
                .with_code("ConflictException"))
            }
            None => {
                let id = self.new_id();
                let now = self.now();
                let mut record = json!({
                    "policyStoreId": id, "arn": place.arn(&id),
                    "validationSettings": {"mode": mode}, "deletionProtection": protected,
                    "createdDate": now, "lastUpdatedDate": now,
                    "tags": tags, "_token": token, "_request": request,
                });
                if let Some(d) = b["description"].as_str() {
                    record["description"] = json!(d);
                }
                self.stores.put(&place.sb, &place.key(&id), &record)?;
                record
            }
        };
        Ok(pick(
            &record,
            &["policyStoreId", "arn", "createdDate", "lastUpdatedDate"],
        ))
    }

    pub(crate) fn get_store(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let mut out = pick(
            &store,
            &[
                "policyStoreId",
                "arn",
                "validationSettings",
                "createdDate",
                "lastUpdatedDate",
                "description",
                "deletionProtection",
            ],
        );
        out["encryptionState"] = json!({"default": {}});
        out["cedarVersion"] = json!("CEDAR_4");
        if b["tags"] == true {
            out["tags"] = store["tags"].clone();
        }
        Ok(out)
    }

    pub(crate) fn list_stores(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let items = self
            .stores
            .list(&place.sb, &place.key(""))
            .into_iter()
            .map(|(k, s)| {
                let names = [
                    "policyStoreId",
                    "arn",
                    "createdDate",
                    "lastUpdatedDate",
                    "description",
                ];
                (k, pick(&s, &names))
            })
            .collect();
        page(b, "policyStores", items)
    }

    pub(crate) fn update_store(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut store) = self.store(place, &b["policyStoreId"])?;
        let mode = validation_mode(&b["validationSettings"])?;
        store["validationSettings"] = json!({ "mode": mode });
        if !b["deletionProtection"].is_null() {
            store["deletionProtection"] = json!(protection(&b["deletionProtection"])?);
        }
        if let Some(d) = b["description"].as_str() {
            store["description"] = json!(d);
        }
        store["lastUpdatedDate"] = json!(self.now());
        self.stores.put(&place.sb, &key, &store)?;
        Ok(pick(
            &store,
            &["policyStoreId", "arn", "createdDate", "lastUpdatedDate"],
        ))
    }

    pub(crate) fn delete_store(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let Ok((key, store)) = self.store(place, &b["policyStoreId"]) else {
            return Ok(json!({}));
        };
        if store["deletionProtection"] == "ENABLED" {
            return Err(CloudError::new(
                ErrorKind::Conflict,
                "The policy store has deletion protection enabled",
            )
            .with_code("InvalidStateException"));
        }
        for (k, alias) in self.aliases.list(&place.sb, &place.key("")) {
            if alias["policyStoreId"] == store["policyStoreId"] {
                self.aliases.delete(&place.sb, &k);
            }
        }
        for owned in [&self.policies, &self.templates, &self.sources] {
            for (k, _) in owned.list(&place.sb, &format!("{key}/")) {
                owned.delete(&place.sb, &k);
            }
        }
        self.stores.delete(&place.sb, &key);
        Ok(json!({}))
    }

    /// The store a `resourceArn` names.
    fn tagged(&self, place: &Place, b: &Value) -> Result<(String, Value), CloudError> {
        let arn = text(&b["resourceArn"]);
        match arn.strip_prefix(&place.arn("")) {
            Some(id) => self.store(place, &json!(id)),
            None => Err(missing("Resource", arn)),
        }
    }

    pub(crate) fn tag(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut store) = self.tagged(place, b)?;
        let old = store["tags"].as_object().cloned().unwrap_or_default();
        store["tags"] = tags(&b["tags"], old)?;
        self.stores.put(&place.sb, &key, &store)?;
        Ok(json!({}))
    }

    pub(crate) fn untag(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut store) = self.tagged(place, b)?;
        if let Some(all) = store["tags"].as_object_mut() {
            for k in b["tagKeys"].as_array().into_iter().flatten() {
                all.remove(text(k));
            }
        }
        self.stores.put(&place.sb, &key, &store)?;
        Ok(json!({}))
    }

    pub(crate) fn list_tags(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, store) = self.tagged(place, b)?;
        Ok(json!({"tags": store["tags"]}))
    }

    pub(crate) fn put_schema(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let source = text(&b["definition"]["cedarJson"]);
        let schema = Schema::parse(source)?;
        let _guard = self.lock();
        let (key, mut store) = self.store(place, &b["policyStoreId"])?;
        let now = self.now();
        if store["_schemaCreated"].is_null() {
            store["_schemaCreated"] = json!(now);
        }
        store["_schema"] = json!(source);
        store["_schemaUpdated"] = json!(now);
        self.stores.put(&place.sb, &key, &store)?;
        Ok(json!({
            "policyStoreId": store["policyStoreId"], "namespaces": schema.namespaces,
            "createdDate": store["_schemaCreated"], "lastUpdatedDate": now,
        }))
    }

    pub(crate) fn get_schema(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let Some(schema) = self.schema(&store)? else {
            return Err(missing("Schema of policy store", text(&b["policyStoreId"])));
        };
        Ok(json!({
            "policyStoreId": store["policyStoreId"], "schema": store["_schema"],
            "createdDate": store["_schemaCreated"], "lastUpdatedDate": store["_schemaUpdated"],
            "namespaces": schema.namespaces,
        }))
    }

    fn owned(
        &self,
        records: &mcle_sdk::Store<Value>,
        kind: &str,
        place: &Place,
        b: &Value,
        member: &str,
    ) -> Result<(String, Value), CloudError> {
        self.store(place, &b["policyStoreId"])?;
        let id = text(&b[member]);
        let key = place.key(&format!("{}/{id}", text(&b["policyStoreId"])));
        match records.get(&place.sb, &key) {
            Some(r) => Ok((key, r)),
            None => Err(missing(kind, id)),
        }
    }

    fn policy(&self, place: &Place, b: &Value) -> Result<(String, Value), CloudError> {
        self.owned(&self.policies, "Policy", place, b, "policyId")
    }

    fn template(&self, place: &Place, b: &Value) -> Result<(String, Value), CloudError> {
        self.owned(
            &self.templates,
            "Policy template",
            place,
            b,
            "policyTemplateId",
        )
    }

    /// The names of `name` policies or templates in use must differ within a store.
    fn unused_name(
        records: &mcle_sdk::Store<Value>,
        place: &Place,
        store: &str,
        name: &str,
        except: &str,
    ) -> Result<(), CloudError> {
        let taken = !name.is_empty()
            && records
                .list(&place.sb, &place.key(&format!("{store}/")))
                .iter()
                .any(|(k, r)| k != except && r["name"] == name);
        match taken {
            true => Err(
                CloudError::new(ErrorKind::Conflict, format!("The name {name} is in use"))
                    .with_code("ConflictException"),
            ),
            false => Ok(()),
        }
    }

    pub(crate) fn create_policy(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let store_id = text(&store["policyStoreId"]);
        let definition = &b["definition"];
        let id = self.new_id();
        let now = self.now();
        let mut record = json!({
            "policyStoreId": store_id, "policyId": id,
            "createdDate": now, "lastUpdatedDate": now,
        });
        if let Some(statement) = definition["static"]["statement"].as_str() {
            let policy = self.accepted(&store, statement)?;
            if policy.slots() != (false, false) {
                return Err(invalid("A static policy cannot have template slots"));
            }
            record["policyType"] = json!("STATIC");
            record["definition"] = json!({"static": definition["static"]});
            summary(&mut record, &policy);
        } else if definition["templateLinked"].is_object() {
            let link = &definition["templateLinked"];
            let lookup = json!({"policyStoreId": store_id,
                "policyTemplateId": link["policyTemplateId"]});
            let (_, template) = self.template(place, &lookup)?;
            let policy = one(text(&template["statement"]))?;
            let wanted = policy.slots();
            if (!link["principal"].is_null(), !link["resource"].is_null()) != wanted {
                return Err(invalid(
                    "Give a principal and a resource exactly where the template has their slots",
                ));
            }
            let principal = wanted.0.then(|| uid(&link["principal"])).transpose()?;
            let resource = wanted.1.then(|| uid(&link["resource"])).transpose()?;
            record["policyType"] = json!("TEMPLATE_LINKED");
            record["definition"] = json!({"templateLinked": link});
            summary(
                &mut record,
                &policy.link(principal.as_ref(), resource.as_ref()),
            );
        } else {
            return Err(invalid("definition needs static or templateLinked"));
        }
        let name = text(&b["name"]);
        Self::unused_name(&self.policies, place, store_id, name, "")?;
        if !name.is_empty() {
            record["name"] = json!(name);
        }
        self.policies
            .put(&place.sb, &place.key(&format!("{store_id}/{id}")), &record)?;
        Ok(pick(&record, &CREATED_POLICY))
    }

    pub(crate) fn update_policy(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let (key, mut record) = self.policy(place, b)?;
        if !b["definition"].is_null() {
            if record["policyType"] != "STATIC" {
                return Err(invalid("Only a static policy can be updated"));
            }
            let change = &b["definition"]["static"];
            let old = one(text(&record["definition"]["static"]["statement"]))?;
            let new = self.accepted(&store, text(&change["statement"]))?;
            if new.slots() != (false, false)
                || (new.effect, &new.principal, &new.resource)
                    != (old.effect, &old.principal, &old.resource)
            {
                return Err(invalid(
                    "An update cannot change the effect, principal or resource of a policy",
                ));
            }
            record["definition"]["static"]["statement"] = change["statement"].clone();
            if !change["description"].is_null() {
                record["definition"]["static"]["description"] = change["description"].clone();
            }
            if let Some(all) = record.as_object_mut() {
                all.remove("actions");
            }
            summary(&mut record, &new);
        }
        if let Some(name) = b["name"].as_str() {
            let store_id = text(&store["policyStoreId"]);
            Self::unused_name(&self.policies, place, store_id, name, &key)?;
            record["name"] = json!(name);
        }
        record["lastUpdatedDate"] = json!(self.now());
        self.policies.put(&place.sb, &key, &record)?;
        Ok(pick(&record, &CREATED_POLICY))
    }

    /// A policy with its definition; a linked one names its template's current text elsewhere.
    pub(crate) fn get_policy(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, record) = self.policy(place, b)?;
        let mut out = pick(&record, &CREATED_POLICY);
        out["definition"] = record["definition"].clone();
        if !record["name"].is_null() {
            out["name"] = record["name"].clone();
        }
        Ok(out)
    }

    pub(crate) fn batch_get_policy(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let wanted = b["requests"].as_array().cloned().unwrap_or_default();
        if wanted.is_empty() || wanted.len() > 100 {
            return Err(invalid("requests holds 1 to 100 policies"));
        }
        let (mut results, mut errors) = (Vec::new(), Vec::new());
        for r in &wanted {
            match self.policy(place, r) {
                Ok((_, record)) => results.push(pick(
                    &record,
                    &[
                        "policyStoreId",
                        "policyId",
                        "policyType",
                        "definition",
                        "createdDate",
                        "lastUpdatedDate",
                        "name",
                    ],
                )),
                Err(e) => {
                    let code = match self.store(place, &r["policyStoreId"]) {
                        Ok(_) => "POLICY_NOT_FOUND",
                        Err(_) => "POLICY_STORE_NOT_FOUND",
                    };
                    errors.push(json!({"code": code, "policyStoreId": r["policyStoreId"],
                        "policyId": r["policyId"], "message": e.message}));
                }
            }
        }
        Ok(json!({"results": results, "errors": errors}))
    }

    pub(crate) fn list_policies(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let filter = &b["filter"];
        let entity = |record: &Value, member: &str| match &filter[member] {
            Value::Null => true,
            f if f["unspecified"] == true => record[member].is_null(),
            f => record[member] == f["identifier"],
        };
        let prefix = place.key(&format!("{}/", text(&store["policyStoreId"])));
        let items = self
            .policies
            .list(&place.sb, &prefix)
            .into_iter()
            .filter(|(_, r)| {
                entity(r, "principal")
                    && entity(r, "resource")
                    && filter["policyType"]
                        .as_str()
                        .is_none_or(|t| r["policyType"] == t)
                    && filter["policyTemplateId"]
                        .as_str()
                        .is_none_or(|t| r["definition"]["templateLinked"]["policyTemplateId"] == t)
            })
            .map(|(k, r)| {
                let mut item = pick(&r, &CREATED_POLICY);
                item["definition"] = r["definition"].clone();
                // A list leaves the statement out.
                if let Some(d) = item["definition"]["static"].as_object_mut() {
                    d.remove("statement");
                }
                if !r["name"].is_null() {
                    item["name"] = r["name"].clone();
                }
                (k, item)
            })
            .collect();
        page(b, "policies", items)
    }

    pub(crate) fn delete_policy(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        self.store(place, &b["policyStoreId"])?;
        if let Ok((key, _)) = self.policy(place, b) {
            self.policies.delete(&place.sb, &key);
        }
        Ok(json!({}))
    }

    /// A template's statement: in the subset, with at least one slot.
    fn template_statement(&self, store: &Value, statement: &str) -> Result<Policy, CloudError> {
        let policy = self.accepted(store, statement)?;
        if policy.slots() == (false, false) {
            return Err(invalid("A template needs ?principal or ?resource"));
        }
        Ok(policy)
    }

    pub(crate) fn create_template(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let store_id = text(&store["policyStoreId"]);
        self.template_statement(&store, text(&b["statement"]))?;
        let id = self.new_id();
        let now = self.now();
        let mut record = json!({
            "policyStoreId": store_id, "policyTemplateId": id, "statement": b["statement"],
            "createdDate": now, "lastUpdatedDate": now,
        });
        let name = text(&b["name"]);
        Self::unused_name(&self.templates, place, store_id, name, "")?;
        for member in ["name", "description"] {
            if !b[member].is_null() {
                record[member] = b[member].clone();
            }
        }
        self.templates
            .put(&place.sb, &place.key(&format!("{store_id}/{id}")), &record)?;
        Ok(pick(&record, &CREATED_TEMPLATE))
    }

    pub(crate) fn get_template(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        Ok(self.template(place, b)?.1)
    }

    pub(crate) fn list_templates(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let prefix = place.key(&format!("{}/", text(&store["policyStoreId"])));
        let items = self
            .templates
            .list(&place.sb, &prefix)
            .into_iter()
            .map(|(k, mut t)| {
                if let Some(all) = t.as_object_mut() {
                    all.remove("statement");
                }
                (k, t)
            })
            .collect();
        page(b, "policyTemplates", items)
    }

    /// Policies linked to the template follow its new text, whose scope cannot change.
    pub(crate) fn update_template(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (_, store) = self.store(place, &b["policyStoreId"])?;
        let (key, mut record) = self.template(place, b)?;
        let old = one(text(&record["statement"]))?;
        let new = self.template_statement(&store, text(&b["statement"]))?;
        if (new.effect, &new.principal, &new.resource)
            != (old.effect, &old.principal, &old.resource)
        {
            return Err(invalid(
                "An update cannot change the effect, principal or resource of a template",
            ));
        }
        record["statement"] = b["statement"].clone();
        if let Some(name) = b["name"].as_str() {
            let store_id = text(&store["policyStoreId"]);
            Self::unused_name(&self.templates, place, store_id, name, &key)?;
            record["name"] = json!(name);
        }
        if !b["description"].is_null() {
            record["description"] = b["description"].clone();
        }
        record["lastUpdatedDate"] = json!(self.now());
        self.templates.put(&place.sb, &key, &record)?;
        Ok(pick(&record, &CREATED_TEMPLATE))
    }

    /// Deletes a template and the policies linked to it.
    pub(crate) fn delete_template(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        self.store(place, &b["policyStoreId"])?;
        if let Ok((key, template)) = self.template(place, b) {
            let prefix = place.key(&format!("{}/", text(&template["policyStoreId"])));
            for (k, p) in self.policies.list(&place.sb, &prefix) {
                if p["definition"]["templateLinked"]["policyTemplateId"]
                    == template["policyTemplateId"]
                {
                    self.policies.delete(&place.sb, &k);
                }
            }
            self.templates.delete(&place.sb, &key);
        }
        Ok(json!({}))
    }

    /// A store's policies as they are evaluated.
    pub(crate) fn evaluated(
        &self,
        place: &Place,
        store: &str,
    ) -> Result<Vec<(String, Policy)>, CloudError> {
        let prefix = place.key(&format!("{store}/"));
        let mut out = Vec::new();
        for (_, record) in self.policies.list(&place.sb, &prefix) {
            let linked = &record["definition"]["templateLinked"];
            let policy = if linked.is_object() {
                let template = place.key(&format!("{store}/{}", text(&linked["policyTemplateId"])));
                let template = self
                    .templates
                    .get(&place.sb, &template)
                    .ok_or_else(|| CloudError::internal("a linked template is gone"))?;
                let slot = |v: &Value| (!v.is_null()).then(|| uid(v)).transpose();
                one(text(&template["statement"]))?.link(
                    slot(&linked["principal"])?.as_ref(),
                    slot(&linked["resource"])?.as_ref(),
                )
            } else {
                one(text(&record["definition"]["static"]["statement"]))?
            };
            out.push((text(&record["policyId"]).to_string(), policy));
        }
        Ok(out)
    }
}

const CREATED_POLICY: [&str; 9] = [
    "policyStoreId",
    "policyId",
    "policyType",
    "principal",
    "resource",
    "actions",
    "createdDate",
    "lastUpdatedDate",
    "effect",
];

const CREATED_TEMPLATE: [&str; 4] = [
    "policyStoreId",
    "policyTemplateId",
    "createdDate",
    "lastUpdatedDate",
];
