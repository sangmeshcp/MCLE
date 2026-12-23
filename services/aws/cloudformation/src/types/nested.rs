//! `AWS::CloudFormation::Stack`: a child stack, driven through CloudFormation's own operations.

use super::*;
use std::time::Duration;

pub const TYPE: &str = "AWS::CloudFormation::Stack";
const PROPERTIES: &[Prop] = &[
    p("TemplateURL", Kind::Str).req(),
    p("Parameters", Kind::Json),
    p("Tags", TAGS),
    p("TimeoutInMinutes", Kind::Num),
];

/// The root stack's resources are made at call depth 1.
const MAX_NESTING: u8 = 5;

pub struct Nested;

fn cfn(e: CloudError) -> StackError {
    failed("CloudFormation", e)
}

fn arguments(api: &Api<'_>, props: &Value, body: &mut Value) {
    body["TemplateURL"] = props["TemplateURL"].clone();
    body["Parameters"] = props["Parameters"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            let v = match v {
                Value::Array(a) => a.iter().map(text).collect::<Vec<_>>().join(","),
                v => text(v),
            };
            json!({"ParameterKey": k, "ParameterValue": v})
        })
        .collect();
    body["Capabilities"] = api.0.extra["Capabilities"].clone();
    body["Tags"] = tag_list(&tags(api, &props["Tags"]));
}

async fn describe(api: &Api<'_>, id: &str) -> Result<Value, StackError> {
    let out = api
        .call(
            "cloudformation",
            "DescribeStacks",
            json!({ "StackName": id }),
        )
        .await
        .map_err(cfn)?;
    Ok(match &out["Stacks"]["member"] {
        Value::Null => out["Stacks"][0].clone(),
        one => one.clone(),
    })
}

fn members(v: &Value) -> Vec<&Value> {
    match v.get("member").unwrap_or(v) {
        Value::Array(a) => a.iter().collect(),
        v @ Value::Object(_) => vec![v],
        _ => Vec::new(),
    }
}

/// Where the child stands, as the parent's resource sees it.
async fn poll(cx: &StackCx, state: Value) -> Result<Progress, StackError> {
    let api = Api(cx);
    let id = text(&state["id"]);
    let kind = text(&state["kind"]);
    let stack = describe(&api, &id).await?;
    let status = text(&stack["StackStatus"]);
    let physical = Physical {
        id: id.clone(),
        attributes: Value::Object(
            members(&stack["Outputs"])
                .into_iter()
                .map(|o| {
                    (
                        format!("Outputs.{}", text(&o["OutputKey"])),
                        o["OutputValue"].clone(),
                    )
                })
                .collect(),
        ),
        data: Value::Null,
    };
    if status.ends_with("_IN_PROGRESS") {
        return Ok(Progress::Wait {
            after: Duration::from_millis(100),
            state,
            physical: (kind == "create").then(|| Box::new(physical)),
        });
    }
    let succeeded = match kind.as_str() {
        "create" => status == "CREATE_COMPLETE",
        "update" => status == "UPDATE_COMPLETE",
        _ => status == "DELETE_COMPLETE",
    };
    if succeeded {
        return Ok(Progress::Done(physical));
    }
    let error = StackError::new(format!(
        "Embedded stack {id} was not successfully {kind}d: {status} {}",
        text(&stack["StackStatusReason"])
    ));
    Err(if kind == "create" {
        error.with_physical(physical)
    } else {
        error
    })
}

#[async_trait::async_trait]
impl ResourceProvider for Nested {
    fn validate(&self, properties: &Value) -> Result<(), StackError> {
        check_object(
            properties.as_object().unwrap_or(&Map::new()),
            PROPERTIES,
            "",
        )
    }

    fn impact(&self, old: &Value, new: &Value) -> Impact {
        // The template at the URL may have changed even when the URL has not, but AWS only
        // looks at the properties.
        if old == new {
            Impact::NoChange
        } else {
            Impact::InPlace
        }
    }

    async fn create(&self, cx: &StackCx, props: Value) -> Result<Progress, StackError> {
        if cx.depth > MAX_NESTING + 1 {
            return Err(StackError::new(format!(
                "MCLE nests stacks at most {MAX_NESTING} deep"
            )));
        }
        let api = Api(cx);
        let mut name = api.name(128).replace('_', "-");
        name.truncate(128);
        let mut body = json!({ "StackName": name });
        arguments(&api, &props, &mut body);
        let id = match api.call("cloudformation", "CreateStack", body).await {
            Ok(out) => text(&out["StackId"]),
            Err(e) if cx.resumed && e.code == "AlreadyExistsException" => {
                text(&describe(&api, &name).await?["StackId"])
            }
            Err(e) => return Err(cfn(e)),
        };
        poll(cx, json!({"id": id, "kind": "create"})).await
    }

    async fn update(
        &self,
        cx: &StackCx,
        current: &Physical,
        _: Value,
        props: Value,
    ) -> Result<Progress, StackError> {
        let api = Api(cx);
        let mut body = json!({ "StackName": current.id });
        arguments(&api, &props, &mut body);
        match api.call("cloudformation", "UpdateStack", body).await {
            Ok(_) => poll(cx, json!({"id": current.id, "kind": "update"})).await,
            Err(e) if e.message.contains("No updates are to be performed") => {
                Ok(Progress::Done(current.clone()))
            }
            Err(e) => Err(cfn(e)),
        }
    }

    async fn delete(
        &self,
        cx: &StackCx,
        current: &Physical,
        _: Value,
    ) -> Result<Progress, StackError> {
        let api = Api(cx);
        api.call(
            "cloudformation",
            "DeleteStack",
            json!({"StackName": current.id}),
        )
        .await
        .map_err(cfn)?;
        poll(cx, json!({"id": current.id, "kind": "delete"})).await
    }

    async fn resume(&self, cx: &StackCx, state: Value) -> Result<Progress, StackError> {
        poll(cx, state).await
    }
}
