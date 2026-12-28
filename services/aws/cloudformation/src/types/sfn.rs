//! Step Functions state machines.

use super::*;

pub static STATE_MACHINE: TypeDef = TypeDef {
    name: "AWS::StepFunctions::StateMachine",
    props: &[
        p("StateMachineName", Kind::Str).fixed(),
        p("StateMachineType", Kind::Enum(&["STANDARD", "EXPRESS"])).fixed(),
        p("Definition", Kind::Json),
        p("DefinitionString", Kind::Str),
        p("DefinitionSubstitutions", Kind::Json),
        p("RoleArn", Kind::Str).req(),
        p("Tags", TAGS),
    ],
    attributes: &["Arn", "Name"],
    handler: &StateMachine,
};

struct StateMachine;

fn sfn(e: CloudError) -> StackError {
    failed("StepFunctions", e)
}

fn definition(props: &Value) -> Result<String, StackError> {
    let mut text_ =
        match (&props["Definition"], &props["DefinitionString"]) {
            (Value::Null, Value::Null) => return Err(StackError::new(
                "Property validation failure: a state machine needs Definition or DefinitionString",
            )),
            (Value::Null, s) => text(s),
            (d, Value::Null) => d.to_string(),
            _ => {
                return Err(StackError::new(
                    "Property validation failure: Definition and DefinitionString are exclusive",
                ))
            }
        };
    for (k, v) in props["DefinitionSubstitutions"]
        .as_object()
        .into_iter()
        .flatten()
    {
        text_ = text_.replace(&format!("${{{k}}}"), &text(v));
    }
    Ok(text_)
}

fn tag_body(tags: &[(String, String)]) -> Value {
    tags.iter()
        .map(|(k, v)| json!({"key": k, "value": v}))
        .collect()
}

#[async_trait::async_trait]
impl Handler for StateMachine {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["StateMachineName"] {
            Value::Null => api.name(80),
            v => text(v),
        };
        let mut body = json!({
            "name": name,
            "definition": definition(props)?,
            "roleArn": props["RoleArn"],
        });
        if !props["StateMachineType"].is_null() {
            body["type"] = props["StateMachineType"].clone();
        }
        let tags = tags(api, &props["Tags"]);
        if !tags.is_empty() {
            body["tags"] = tag_body(&tags);
        }
        let out = api
            .call("sfn", "CreateStateMachine", body)
            .await
            .map_err(sfn)?;
        let arn = text(&out["stateMachineArn"]);
        Ok(Physical {
            attributes: json!({"Arn": arn, "Name": name}),
            id: arn,
            data: Value::Null,
        })
    }

    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        let (before, after) = (definition(old)?, definition(new)?);
        if before != after || old["RoleArn"] != new["RoleArn"] {
            api.call(
                "sfn",
                "UpdateStateMachine",
                json!({"stateMachineArn": current.id, "definition": after, "roleArn": new["RoleArn"]}),
            )
            .await
            .map_err(sfn)?;
        }
        if old["Tags"] != new["Tags"] {
            let after = tags(api, &new["Tags"]);
            kept("UntagResource", &tags(api, &old["Tags"]), &after)?;
            api.call(
                "sfn",
                "TagResource",
                json!({"resourceArn": current.id, "tags": tag_body(&after)}),
            )
            .await
            .map_err(sfn)?;
        }
        Ok(current.clone())
    }

    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "StepFunctions",
            api.call(
                "sfn",
                "DeleteStateMachine",
                json!({"stateMachineArn": current.id}),
            )
            .await,
        )
    }
}
