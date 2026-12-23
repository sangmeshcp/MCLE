use super::*;

const GENERATE: &[Prop] = &[
    p("SecretStringTemplate", Kind::Str),
    p("GenerateStringKey", Kind::Str),
    p("PasswordLength", Kind::Num),
    p("ExcludeCharacters", Kind::Str),
    p("ExcludeLowercase", Kind::Bool),
    p("ExcludeUppercase", Kind::Bool),
    p("ExcludeNumbers", Kind::Bool),
    p("ExcludePunctuation", Kind::Bool),
    p("IncludeSpace", Kind::Bool),
    p("RequireEachIncludedType", Kind::Bool),
];

fn secrets(e: CloudError) -> StackError {
    failed("SecretsManager", e)
}

/// A password as `GenerateSecretString` describes it.
fn password(api: &Api<'_>, spec: &Value) -> Result<String, StackError> {
    let length = match &spec["PasswordLength"] {
        Value::Null => 32,
        v => number(v).as_u64().unwrap_or(0) as usize,
    };
    let excluded = text(&spec["ExcludeCharacters"]);
    let on = |k: &str| !boolean(&spec[k]);
    let mut groups: Vec<Vec<u8>> = Vec::new();
    for (enabled, set) in [
        (on("ExcludeLowercase"), "abcdefghijklmnopqrstuvwxyz"),
        (on("ExcludeUppercase"), "ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
        (on("ExcludeNumbers"), "0123456789"),
        (
            on("ExcludePunctuation"),
            "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~",
        ),
        (boolean(&spec["IncludeSpace"]), " "),
    ] {
        let set: Vec<u8> = set
            .bytes()
            .filter(|b| !excluded.contains(*b as char))
            .collect();
        if enabled && !set.is_empty() {
            groups.push(set);
        }
    }
    let all: Vec<u8> = groups.concat();
    if all.is_empty() || !(1..=4096).contains(&length) {
        return Err(StackError::new("GenerateSecretString allows no password"));
    }
    let ids = &api.0.host.ids;
    let mut out: Vec<char> = ids.pick_alphabet(length, &all).chars().collect();
    if spec["RequireEachIncludedType"].is_null() || boolean(&spec["RequireEachIncludedType"]) {
        for (i, group) in groups.iter().enumerate().take(length) {
            if let Some(c) = ids.pick_alphabet(1, group).chars().next() {
                out[i] = c;
            }
        }
    }
    Ok(out.into_iter().collect())
}

fn secret_string(api: &Api<'_>, props: &Value) -> Result<Option<String>, StackError> {
    let spec = &props["GenerateSecretString"];
    if spec.is_null() {
        return Ok((!props["SecretString"].is_null()).then(|| text(&props["SecretString"])));
    }
    if !props["SecretString"].is_null() {
        return Err(StackError::new(
            "You can't specify both SecretString and GenerateSecretString",
        ));
    }
    let generated = password(api, spec)?;
    let key = &spec["GenerateStringKey"];
    let template = &spec["SecretStringTemplate"];
    match (key.is_null(), template.is_null()) {
        (true, true) => Ok(Some(generated)),
        (false, false) => {
            let mut v: Value = serde_json::from_str(&text(template))
                .ok()
                .filter(Value::is_object)
                .ok_or_else(|| StackError::new("SecretStringTemplate must be a JSON object"))?;
            v[text(key)] = json!(generated);
            Ok(Some(v.to_string()))
        }
        _ => Err(StackError::new(
            "GenerateStringKey and SecretStringTemplate go together",
        )),
    }
}

pub static SECRET: TypeDef = TypeDef {
    name: "AWS::SecretsManager::Secret",
    props: &[
        p("Name", Kind::Str).fixed(),
        p("Description", Kind::Str),
        p("SecretString", Kind::Str),
        p("GenerateSecretString", Kind::Struct(GENERATE)),
        p("KmsKeyId", Kind::Str),
        p("Tags", TAGS),
    ],
    attributes: &["Id"],
    handler: &Secret,
};

struct Secret;

fn secret(arn: &Value) -> Physical {
    Physical {
        id: text(arn),
        attributes: json!({ "Id": arn }),
        data: Value::Null,
    }
}

#[async_trait::async_trait]
impl Handler for Secret {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["Name"] {
            Value::Null => api.name(256),
            v => text(v),
        };
        let found = exists(
            "SecretsManager",
            api.call(
                "secretsmanager",
                "DescribeSecret",
                json!({ "SecretId": name }),
            )
            .await,
        )?;
        claim(api, found.is_some(), "AWS::SecretsManager::Secret", &name)?;
        if let Some(out) = found {
            return Ok(secret(&out["ARN"]));
        }
        let mut body = json!({"Name": name, "ClientRequestToken": api.0.suffix(32)});
        for k in ["Description", "KmsKeyId"] {
            if !props[k].is_null() {
                body[k] = json!(text(&props[k]));
            }
        }
        if let Some(s) = secret_string(api, props)? {
            body["SecretString"] = json!(s);
        }
        let tags = tags(api, &props["Tags"]);
        if !tags.is_empty() {
            body["Tags"] = tag_list(&tags);
        }
        let out = api
            .call("secretsmanager", "CreateSecret", body)
            .await
            .map_err(secrets)?;
        Ok(secret(&out["ARN"]))
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        if tags(api, &old["Tags"]) != tags(api, &new["Tags"]) {
            return Err(StackError::new(
                "MCLE cannot change the tags of a secret: TagResource is not implemented",
            ));
        }
        let mut body = json!({"SecretId": current.id});
        for k in ["Description", "KmsKeyId"] {
            if old[k] != new[k] {
                body[k] = json!(text(&new[k]));
            }
        }
        // A generated value is made again only when its description changes.
        if old["SecretString"] != new["SecretString"]
            || old["GenerateSecretString"] != new["GenerateSecretString"]
        {
            if let Some(s) = secret_string(api, new)? {
                body["SecretString"] = json!(s);
            }
        }
        if body.as_object().is_some_and(|o| o.len() > 1) {
            api.call("secretsmanager", "UpdateSecret", body)
                .await
                .map_err(secrets)?;
        }
        Ok(current.clone())
    }
    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "SecretsManager",
            api.call(
                "secretsmanager",
                "DeleteSecret",
                json!({"SecretId": current.id, "ForceDeleteWithoutRecovery": true}),
            )
            .await,
        )
    }
}

fn kms(e: CloudError) -> StackError {
    failed("Kms", e)
}

pub static KEY: TypeDef = TypeDef {
    name: "AWS::KMS::Key",
    props: &[
        p("Description", Kind::Str),
        p("KeyPolicy", Kind::Json),
        p("KeyUsage", Kind::Str).fixed(),
        p("KeySpec", Kind::Str).fixed(),
        p("MultiRegion", Kind::Bool).fixed(),
        p("Enabled", Kind::Bool),
        p("EnableKeyRotation", Kind::Bool),
        p("PendingWindowInDays", Kind::Num),
        p("Tags", TAGS),
    ],
    attributes: &["Arn", "KeyId"],
    handler: &Key,
};

struct Key;

async fn key_call(api: &Api<'_>, op: &str, id: &str, mut body: Value) -> Result<(), StackError> {
    body["KeyId"] = json!(id);
    api.call("kms", op, body).await.map(drop).map_err(kms)
}

async fn switches(api: &Api<'_>, id: &str, old: &Value, new: &Value) -> Result<(), StackError> {
    let enabled = |v: &Value| v["Enabled"].is_null() || boolean(&v["Enabled"]);
    let rotates = |v: &Value| boolean(&v["EnableKeyRotation"]);
    if rotates(old) != rotates(new) {
        let op = if rotates(new) {
            "EnableKeyRotation"
        } else {
            "DisableKeyRotation"
        };
        key_call(api, op, id, json!({})).await?;
    }
    if enabled(old) != enabled(new) {
        let op = if enabled(new) {
            "EnableKey"
        } else {
            "DisableKey"
        };
        key_call(api, op, id, json!({})).await?;
    }
    Ok(())
}

#[async_trait::async_trait]
impl Handler for Key {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let mut body = json!({});
        for k in ["Description", "KeyUsage", "KeySpec"] {
            if !props[k].is_null() {
                body[k] = json!(text(&props[k]));
            }
        }
        if !props["MultiRegion"].is_null() {
            body["MultiRegion"] = json!(boolean(&props["MultiRegion"]));
        }
        if !props["KeyPolicy"].is_null() {
            body["Policy"] = json!(match &props["KeyPolicy"] {
                Value::String(s) => s.clone(),
                v => v.to_string(),
            });
        }
        let tags = tags(api, &props["Tags"]);
        if !tags.is_empty() {
            body["Tags"] = tags
                .iter()
                .map(|(k, v)| json!({"TagKey": k, "TagValue": v}))
                .collect();
        }
        let out = api.call("kms", "CreateKey", body).await.map_err(kms)?;
        let id = text(&out["KeyMetadata"]["KeyId"]);
        let made = Physical {
            attributes: json!({"Arn": out["KeyMetadata"]["Arn"], "KeyId": id}),
            id: id.clone(),
            data: Value::Null,
        };
        switches(api, &id, &Value::Null, props)
            .await
            .map_err(|e| e.with_physical(made.clone()))?;
        Ok(made)
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        if tags(api, &old["Tags"]) != tags(api, &new["Tags"]) {
            return Err(StackError::new(
                "MCLE stacks do not change the tags of a key",
            ));
        }
        if old["Description"] != new["Description"] {
            let body = json!({"Description": text(&new["Description"])});
            key_call(api, "UpdateKeyDescription", &current.id, body).await?;
        }
        if old["KeyPolicy"] != new["KeyPolicy"] && !new["KeyPolicy"].is_null() {
            let body = json!({"PolicyName": "default", "Policy": new["KeyPolicy"].to_string()});
            key_call(api, "PutKeyPolicy", &current.id, body).await?;
        }
        switches(api, &current.id, old, new).await?;
        Ok(current.clone())
    }
    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError> {
        let mut body = json!({"KeyId": current.id});
        if !props["PendingWindowInDays"].is_null() {
            body["PendingWindowInDays"] = number(&props["PendingWindowInDays"]);
        }
        match api.call("kms", "ScheduleKeyDeletion", body).await {
            // Already scheduled.
            Err(e) if e.code == "KMSInvalidStateException" => Ok(()),
            out => gone("Kms", out),
        }
    }
}

pub static KMS_ALIAS: TypeDef = TypeDef {
    name: "AWS::KMS::Alias",
    props: &[
        p("AliasName", Kind::Str).req().fixed(),
        p("TargetKeyId", Kind::Str).req(),
    ],
    attributes: &[],
    handler: &KmsAlias,
};

struct KmsAlias;

fn named(props: &Value) -> Physical {
    Physical {
        id: text(&props["AliasName"]),
        ..Default::default()
    }
}

#[async_trait::async_trait]
impl Handler for KmsAlias {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let body = json!({"AliasName": props["AliasName"], "TargetKeyId": props["TargetKeyId"]});
        match api.call("kms", "CreateAlias", body).await {
            Err(e) if e.kind == ErrorKind::AlreadyExists && api.0.resumed => Ok(named(props)),
            Err(e) => Err(kms(e)),
            Ok(_) => Ok(named(props)),
        }
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        _: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        api.call(
            "kms",
            "UpdateAlias",
            json!({"AliasName": current.id, "TargetKeyId": new["TargetKeyId"]}),
        )
        .await
        .map_err(kms)?;
        Ok(current.clone())
    }
    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "Kms",
            api.call("kms", "DeleteAlias", json!({"AliasName": current.id}))
                .await,
        )
    }
}
