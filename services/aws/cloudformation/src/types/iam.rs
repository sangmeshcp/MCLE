use super::*;

const INLINE: &[Prop] = &[
    p("PolicyName", Kind::Str).req(),
    p("PolicyDocument", Kind::Json).req(),
];

fn doc(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn fail(e: CloudError) -> StackError {
    failed("Iam", e)
}

/// Names that are in `a` and not in `b`.
fn only<'a>(a: &'a Value, b: &'a Value) -> impl Iterator<Item = &'a Value> {
    list(a).filter(move |x| list(b).all(|y| y != *x))
}

pub static ROLE: TypeDef = TypeDef {
    name: "AWS::IAM::Role",
    props: &[
        p("RoleName", Kind::Str).fixed(),
        p("Path", Kind::Str).fixed(),
        p("AssumeRolePolicyDocument", Kind::Json).req(),
        p("Description", Kind::Str),
        p("MaxSessionDuration", Kind::Num),
        p("PermissionsBoundary", Kind::Str),
        p("ManagedPolicyArns", Kind::List(&Kind::Str)),
        p("Policies", Kind::List(&Kind::Struct(INLINE))),
        p("Tags", TAGS),
    ],
    attributes: &["Arn", "RoleId"],
    handler: &Role,
};

struct Role;

async fn role_policies(
    api: &Api<'_>,
    name: &str,
    old: &Value,
    new: &Value,
) -> Result<(), StackError> {
    for arn in only(&new["ManagedPolicyArns"], &old["ManagedPolicyArns"]) {
        api.call(
            "iam",
            "AttachRolePolicy",
            json!({"RoleName": name, "PolicyArn": arn}),
        )
        .await
        .map_err(fail)?;
    }
    for p in only(&new["Policies"], &old["Policies"]) {
        api.call(
            "iam",
            "PutRolePolicy",
            json!({"RoleName": name, "PolicyName": p["PolicyName"], "PolicyDocument": doc(&p["PolicyDocument"])}),
        )
        .await
        .map_err(fail)?;
    }
    for arn in only(&old["ManagedPolicyArns"], &new["ManagedPolicyArns"]) {
        gone(
            "Iam",
            api.call(
                "iam",
                "DetachRolePolicy",
                json!({"RoleName": name, "PolicyArn": arn}),
            )
            .await,
        )?;
    }
    for p in list(&old["Policies"]) {
        if list(&new["Policies"]).all(|x| x["PolicyName"] != p["PolicyName"]) {
            gone(
                "Iam",
                api.call(
                    "iam",
                    "DeleteRolePolicy",
                    json!({"RoleName": name, "PolicyName": p["PolicyName"]}),
                )
                .await,
            )?;
        }
    }
    Ok(())
}

#[async_trait::async_trait]
impl Handler for Role {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["RoleName"] {
            Value::Null => api.name(64),
            v => text(v),
        };
        let found = exists(
            "Iam",
            api.call("iam", "GetRole", json!({ "RoleName": name }))
                .await,
        )?;
        claim(api, found.is_some(), "AWS::IAM::Role", &name)?;
        let out = match found {
            Some(out) => out,
            None => {
                let mut body = json!({
                    "RoleName": name,
                    "AssumeRolePolicyDocument": doc(&props["AssumeRolePolicyDocument"]),
                });
                for k in ["Path", "Description", "PermissionsBoundary"] {
                    if !props[k].is_null() {
                        body[k] = json!(text(&props[k]));
                    }
                }
                if !props["MaxSessionDuration"].is_null() {
                    body["MaxSessionDuration"] = number(&props["MaxSessionDuration"]);
                }
                let tags = tags(api, &props["Tags"]);
                if !tags.is_empty() {
                    body["Tags"] = tag_list(&tags);
                }
                api.call("iam", "CreateRole", body).await.map_err(fail)?
            }
        };
        let made = Physical {
            id: name.clone(),
            attributes: json!({"Arn": out["Role"]["Arn"], "RoleId": out["Role"]["RoleId"]}),
            data: Value::Null,
        };
        role_policies(api, &name, &Value::Null, props)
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
        let name = &current.id;
        let changed = |k: &str| old[k] != new[k];
        if tags(api, &old["Tags"]) != tags(api, &new["Tags"]) {
            return Err(StackError::new(
                "MCLE cannot change the tags of an existing role: TagRole is not implemented",
            ));
        }
        if changed("AssumeRolePolicyDocument") {
            api.call(
                "iam",
                "UpdateAssumeRolePolicy",
                json!({"RoleName": name, "PolicyDocument": doc(&new["AssumeRolePolicyDocument"])}),
            )
            .await
            .map_err(fail)?;
        }
        if changed("Description") || changed("MaxSessionDuration") {
            let max = match &new["MaxSessionDuration"] {
                Value::Null => json!(3600),
                v => number(v),
            };
            api.call(
                "iam",
                "UpdateRole",
                json!({"RoleName": name, "Description": text(&new["Description"]), "MaxSessionDuration": max}),
            )
            .await
            .map_err(fail)?;
        }
        if changed("PermissionsBoundary") {
            let (op, mut body) = match &new["PermissionsBoundary"] {
                Value::Null => ("DeleteRolePermissionsBoundary", json!({})),
                v => (
                    "PutRolePermissionsBoundary",
                    json!({"PermissionsBoundary": v}),
                ),
            };
            body["RoleName"] = json!(name);
            api.call("iam", op, body).await.map_err(fail)?;
        }
        role_policies(api, name, old, new).await?;
        Ok(current.clone())
    }

    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError> {
        match role_policies(api, &current.id, props, &Value::Null).await {
            Err(e) if e.code != "NoSuchEntity" => return Err(e),
            _ => {}
        }
        gone(
            "Iam",
            api.call("iam", "DeleteRole", json!({ "RoleName": current.id }))
                .await,
        )
    }
}

/// Puts or removes an inline policy on every role and user it names.
async fn attach_inline(api: &Api<'_>, old: &Value, new: &Value) -> Result<(), StackError> {
    let name = &new["PolicyName"];
    let renamed = old["PolicyName"] != *name;
    for (field, put, delete, member) in [
        ("Roles", "PutRolePolicy", "DeleteRolePolicy", "RoleName"),
        ("Users", "PutUserPolicy", "DeleteUserPolicy", "UserName"),
    ] {
        for who in list(&new[field]) {
            let mut body =
                json!({"PolicyName": name, "PolicyDocument": doc(&new["PolicyDocument"])});
            body[member] = who.clone();
            api.call("iam", put, body).await.map_err(fail)?;
        }
        for who in list(&old[field]) {
            if renamed || list(&new[field]).all(|x| x != who) {
                let mut body = json!({"PolicyName": old["PolicyName"]});
                body[member] = who.clone();
                gone("Iam", api.call("iam", delete, body).await)?;
            }
        }
    }
    Ok(())
}

pub static POLICY: TypeDef = TypeDef {
    name: "AWS::IAM::Policy",
    props: &[
        p("PolicyName", Kind::Str).req(),
        p("PolicyDocument", Kind::Json).req(),
        p("Roles", Kind::List(&Kind::Str)),
        p("Users", Kind::List(&Kind::Str)),
    ],
    attributes: &["Id"],
    handler: &Policy,
};

struct Policy;

#[async_trait::async_trait]
impl Handler for Policy {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let id = api.name(64);
        let made = Physical {
            attributes: json!({ "Id": id }),
            id,
            data: Value::Null,
        };
        attach_inline(api, &Value::Null, props)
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
        attach_inline(api, old, new).await?;
        Ok(current.clone())
    }
    async fn delete(&self, api: &Api<'_>, _: &Physical, props: &Value) -> Result<(), StackError> {
        let mut none = props.clone();
        none["Roles"] = Value::Null;
        none["Users"] = Value::Null;
        // Removal only: nothing is put when no role or user is left.
        attach_inline(api, props, &none).await
    }
}

async fn attach_managed(
    api: &Api<'_>,
    arn: &str,
    old: &Value,
    new: &Value,
) -> Result<(), StackError> {
    for (field, attach, detach, member) in [
        ("Roles", "AttachRolePolicy", "DetachRolePolicy", "RoleName"),
        ("Users", "AttachUserPolicy", "DetachUserPolicy", "UserName"),
    ] {
        for who in only(&new[field], &old[field]) {
            let mut body = json!({ "PolicyArn": arn });
            body[member] = who.clone();
            api.call("iam", attach, body).await.map_err(fail)?;
        }
        for who in only(&old[field], &new[field]) {
            let mut body = json!({ "PolicyArn": arn });
            body[member] = who.clone();
            gone("Iam", api.call("iam", detach, body).await)?;
        }
    }
    Ok(())
}

pub static MANAGED_POLICY: TypeDef = TypeDef {
    name: "AWS::IAM::ManagedPolicy",
    props: &[
        p("ManagedPolicyName", Kind::Str).fixed(),
        p("Path", Kind::Str).fixed(),
        p("Description", Kind::Str).fixed(),
        p("PolicyDocument", Kind::Json).req(),
        p("Roles", Kind::List(&Kind::Str)),
        p("Users", Kind::List(&Kind::Str)),
    ],
    attributes: &["PolicyArn"],
    handler: &ManagedPolicy,
};

struct ManagedPolicy;

#[async_trait::async_trait]
impl Handler for ManagedPolicy {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["ManagedPolicyName"] {
            Value::Null => api.name(128),
            v => text(v),
        };
        let arn = format!("arn:aws:iam::{}:policy/{name}", api.account());
        let found = exists(
            "Iam",
            api.call("iam", "GetPolicy", json!({ "PolicyArn": arn }))
                .await,
        )?;
        claim(api, found.is_some(), "AWS::IAM::ManagedPolicy", &arn)?;
        if found.is_none() {
            let mut body =
                json!({"PolicyName": name, "PolicyDocument": doc(&props["PolicyDocument"])});
            for k in ["Path", "Description"] {
                if !props[k].is_null() {
                    body[k] = json!(text(&props[k]));
                }
            }
            api.call("iam", "CreatePolicy", body).await.map_err(fail)?;
        }
        let made = Physical {
            attributes: json!({ "PolicyArn": arn }),
            id: arn.clone(),
            data: Value::Null,
        };
        attach_managed(api, &arn, &Value::Null, props)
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
        if old["PolicyDocument"] != new["PolicyDocument"] {
            return Err(StackError::new(
                "MCLE cannot change the document of a managed policy: CreatePolicyVersion is not implemented",
            ));
        }
        attach_managed(api, &current.id, old, new).await?;
        Ok(current.clone())
    }
    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError> {
        attach_managed(api, &current.id, props, &Value::Null).await?;
        gone(
            "Iam",
            api.call("iam", "DeletePolicy", json!({ "PolicyArn": current.id }))
                .await,
        )
    }
}

const ROLE_NAMES: Kind = Kind::List(&Kind::Str);

pub static INSTANCE_PROFILE: TypeDef = TypeDef {
    name: "AWS::IAM::InstanceProfile",
    props: &[
        p("InstanceProfileName", Kind::Str).fixed(),
        p("Path", Kind::Str).fixed(),
        p("Roles", ROLE_NAMES).req(),
    ],
    attributes: &["Arn"],
    handler: &InstanceProfile,
};

struct InstanceProfile;

async fn members(api: &Api<'_>, name: &str, old: &Value, new: &Value) -> Result<(), StackError> {
    for role in only(&old["Roles"], &new["Roles"]) {
        gone(
            "Iam",
            api.call(
                "iam",
                "RemoveRoleFromInstanceProfile",
                json!({"InstanceProfileName": name, "RoleName": role}),
            )
            .await,
        )?;
    }
    for role in only(&new["Roles"], &old["Roles"]) {
        api.call(
            "iam",
            "AddRoleToInstanceProfile",
            json!({"InstanceProfileName": name, "RoleName": role}),
        )
        .await
        .map_err(fail)?;
    }
    Ok(())
}

#[async_trait::async_trait]
impl Handler for InstanceProfile {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["InstanceProfileName"] {
            Value::Null => api.name(128),
            v => text(v),
        };
        let found = exists(
            "Iam",
            api.call(
                "iam",
                "GetInstanceProfile",
                json!({ "InstanceProfileName": name }),
            )
            .await,
        )?;
        claim(api, found.is_some(), "AWS::IAM::InstanceProfile", &name)?;
        let out = match found {
            Some(out) => out,
            None => {
                let mut body = json!({ "InstanceProfileName": name });
                if !props["Path"].is_null() {
                    body["Path"] = json!(text(&props["Path"]));
                }
                api.call("iam", "CreateInstanceProfile", body)
                    .await
                    .map_err(fail)?
            }
        };
        let made = Physical {
            id: name.clone(),
            attributes: json!({"Arn": out["InstanceProfile"]["Arn"]}),
            data: Value::Null,
        };
        members(api, &name, &Value::Null, props)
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
        members(api, &current.id, old, new).await?;
        Ok(current.clone())
    }
    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError> {
        members(api, &current.id, props, &Value::Null).await?;
        gone(
            "Iam",
            api.call(
                "iam",
                "DeleteInstanceProfile",
                json!({ "InstanceProfileName": current.id }),
            )
            .await,
        )
    }
}
