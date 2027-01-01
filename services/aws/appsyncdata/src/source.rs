//! The data sources: what a request object returned by resolver code does.

use crate::{Api, AppSyncData};
use base64::Engine as _;
use mcle_cloud_aws::targets::{self, Call};
use mcle_engine_graphql::FieldError;
use mcle_sdk::{CloudError, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

type Fetched = Result<Value, FieldError>;

fn mapping(message: impl Into<String>) -> FieldError {
    FieldError::new(message, "MappingTemplate")
}

/// A DynamoDB attribute value as the plain JSON resolvers see.
fn plain(v: &Value) -> Value {
    let Some((kind, x)) = v.as_object().and_then(|o| o.iter().next()) else {
        return Value::Null;
    };
    let number = |n: &Value| {
        n.as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null)
    };
    match kind.as_str() {
        "N" => number(x),
        "NS" => x.as_array().into_iter().flatten().map(number).collect(),
        "NULL" => Value::Null,
        "M" => item(x),
        "L" => x.as_array().into_iter().flatten().map(plain).collect(),
        _ => x.clone(),
    }
}

fn item(v: &Value) -> Value {
    Value::Object(
        v.as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), plain(v)))
            .collect(),
    )
}

fn item_or_null(v: &Value) -> Value {
    match v.is_object() {
        true => item(v),
        false => Value::Null,
    }
}

/// Moves an expression of a request object into a DynamoDB input under `member`.
fn expression(into: &mut Map<String, Value>, member: &str, from: &Value) {
    let Some(text) = from["expression"].as_str() else {
        return;
    };
    into.insert(member.into(), json!(text));
    for (theirs, ours) in [
        ("expressionNames", "ExpressionAttributeNames"),
        ("expressionValues", "ExpressionAttributeValues"),
    ] {
        if let Some(extra) = from[theirs].as_object().filter(|o| !o.is_empty()) {
            let target = into.entry(ours).or_insert_with(|| json!({}));
            if let Some(target) = target.as_object_mut() {
                target.extend(extra.clone());
            }
        }
    }
}

fn copy(into: &mut Map<String, Value>, request: &Value, members: &[(&str, &str)]) {
    for (theirs, ours) in members {
        if let Some(v) = request.get(theirs).filter(|v| !v.is_null()) {
            into.insert((*ours).into(), v.clone());
        }
    }
}

impl AppSyncData {
    async fn invoke(
        &self,
        ctx: &RequestContext,
        api: &Api,
        role: &str,
        call: Call,
    ) -> Result<OpOutput, CloudError> {
        let who = targets::As {
            sandbox: &ctx.sandbox,
            principal: targets::role_principal(role, "appsync", &api.id, api.arn()),
            origin: targets::resource_id(api.arn()),
            depth: 1,
        };
        targets::invoke(&self.host, who, api.arn(), call).await
    }

    /// The result of `request` against the data source `name`.
    pub(crate) async fn fetch(
        &self,
        ctx: &RequestContext,
        api: &Api,
        name: &str,
        request: &Value,
    ) -> Fetched {
        let source = self
            .records
            .data_sources
            .get(&ctx.sandbox, &format!("{}/{name}", api.key))
            .ok_or_else(|| mapping(format!("No data source named {name}.")))?;
        match source["type"].as_str() {
            Some("NONE") => Ok(request.get("payload").cloned().unwrap_or(Value::Null)),
            Some("AWS_LAMBDA") => self.lambda_source(ctx, api, &source, request).await,
            Some("AMAZON_DYNAMODB") => self.dynamodb(ctx, api, &source, request).await,
            _ => Err(mapping("MCLE cannot resolve this data source type.")),
        }
    }

    async fn lambda_source(
        &self,
        ctx: &RequestContext,
        api: &Api,
        source: &Value,
        request: &Value,
    ) -> Fetched {
        if request["operation"] != "Invoke" {
            return Err(mapping(
                "A Lambda request object needs operation \"Invoke\"; MCLE does not batch.",
            ));
        }
        let function = source["lambdaConfig"]["lambdaFunctionArn"]
            .as_str()
            .unwrap_or_default();
        let payload = request.get("payload").cloned().unwrap_or(Value::Null);
        let mut call = targets::lambda_call(function, &payload);
        let event = request["invocationType"] == "Event";
        if event {
            call.headers
                .push(("x-amz-invocation-type".into(), "Event".into()));
        }
        let role = source["serviceRoleArn"].as_str().unwrap_or_default();
        let lambda = |m: String| FieldError::new(m, "Lambda:Unhandled");
        let out = self
            .invoke(ctx, api, role, call)
            .await
            .map_err(|e| lambda(targets::error_text(&e).1))?;
        if event {
            return Ok(Value::Null);
        }
        let bytes = targets::response_bytes(&out);
        let result: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if out
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-amz-function-error"))
        {
            let message = result["errorMessage"]
                .as_str()
                .unwrap_or("The function failed.");
            let mut error = lambda(message.to_string());
            if let Some(kind) = result["errorType"].as_str() {
                error.error_info = json!({ "errorType": kind });
            }
            return Err(error);
        }
        Ok(result)
    }

    async fn table_call(
        &self,
        ctx: &RequestContext,
        api: &Api,
        source: &Value,
        op: &str,
        input: Value,
    ) -> Fetched {
        let role = source["serviceRoleArn"].as_str().unwrap_or_default();
        let call = Call::new("dynamodb", op, input);
        match self.invoke(ctx, api, role, call).await {
            Ok(out) => Ok(targets::response_json(&out)),
            Err(e) => {
                let (code, message) = targets::error_text(&e);
                let code = code.rsplit('#').next().unwrap_or_default();
                Err(FieldError::new(message, format!("DynamoDB:{code}")))
            }
        }
    }

    async fn dynamodb(
        &self,
        ctx: &RequestContext,
        api: &Api,
        source: &Value,
        r: &Value,
    ) -> Fetched {
        let table = source["dynamodbConfig"]["tableName"]
            .as_str()
            .unwrap_or_default();
        let op = r["operation"].as_str().unwrap_or_default();
        let mut input = Map::new();
        input.insert("TableName".into(), json!(table));
        expression(&mut input, "ConditionExpression", &r["condition"]);
        match op {
            "GetItem" => {
                copy(
                    &mut input,
                    r,
                    &[("key", "Key"), ("consistentRead", "ConsistentRead")],
                );
                expression(&mut input, "ProjectionExpression", &r["projection"]);
                let out = self
                    .table_call(ctx, api, source, "GetItem", Value::Object(input))
                    .await?;
                Ok(item_or_null(&out["Item"]))
            }
            "PutItem" => {
                let mut all = r["attributeValues"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                all.extend(r["key"].as_object().cloned().unwrap_or_default());
                input.insert("Item".into(), Value::Object(all.clone()));
                self.table_call(ctx, api, source, "PutItem", Value::Object(input))
                    .await?;
                Ok(item(&Value::Object(all)))
            }
            "UpdateItem" | "DeleteItem" => {
                copy(&mut input, r, &[("key", "Key")]);
                let returns = match op {
                    "UpdateItem" => {
                        expression(&mut input, "UpdateExpression", &r["update"]);
                        "ALL_NEW"
                    }
                    _ => "ALL_OLD",
                };
                input.insert("ReturnValues".into(), json!(returns));
                let out = self
                    .table_call(ctx, api, source, op, Value::Object(input))
                    .await?;
                Ok(item_or_null(&out["Attributes"]))
            }
            "Query" | "Scan" => {
                copy(
                    &mut input,
                    r,
                    &[
                        ("index", "IndexName"),
                        ("limit", "Limit"),
                        ("consistentRead", "ConsistentRead"),
                        ("select", "Select"),
                        ("segment", "Segment"),
                        ("totalSegments", "TotalSegments"),
                    ],
                );
                if op == "Query" {
                    copy(&mut input, r, &[("scanIndexForward", "ScanIndexForward")]);
                    expression(&mut input, "KeyConditionExpression", &r["query"]);
                }
                expression(&mut input, "FilterExpression", &r["filter"]);
                expression(&mut input, "ProjectionExpression", &r["projection"]);
                if let Some(token) = r["nextToken"].as_str() {
                    let start: Value = B64
                        .decode(token)
                        .ok()
                        .and_then(|b| serde_json::from_slice(&b).ok())
                        .ok_or_else(|| mapping("Invalid nextToken."))?;
                    input.insert("ExclusiveStartKey".into(), start);
                }
                let out = self
                    .table_call(ctx, api, source, op, Value::Object(input))
                    .await?;
                let items: Vec<Value> = out["Items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(item)
                    .collect();
                let next = out
                    .get("LastEvaluatedKey")
                    .filter(|k| k.is_object())
                    .map(|k| B64.encode(k.to_string()));
                Ok(json!({
                    "items": items,
                    "nextToken": next,
                    "scannedCount": out["ScannedCount"],
                }))
            }
            "BatchGetItem" | "BatchPutItem" | "BatchDeleteItem" => {
                self.batch(ctx, api, source, op, r).await
            }
            _ => Err(mapping(format!(
                "MCLE does not run the DynamoDB operation \"{op}\"."
            ))),
        }
    }

    async fn batch(
        &self,
        ctx: &RequestContext,
        api: &Api,
        source: &Value,
        op: &str,
        r: &Value,
    ) -> Fetched {
        let tables = r["tables"]
            .as_object()
            .ok_or_else(|| mapping("A batch operation needs tables."))?;
        let mut data = Map::new();
        let mut unprocessed = Map::new();
        for (table, entries) in tables {
            if op == "BatchGetItem" {
                let keys = entries["keys"].as_array().cloned().unwrap_or_default();
                let mut request = Map::new();
                request.insert("Keys".into(), json!(keys));
                copy(
                    &mut request,
                    entries,
                    &[("consistentRead", "ConsistentRead")],
                );
                let input = json!({"RequestItems": {table: request}});
                let out = self
                    .table_call(ctx, api, source, "BatchGetItem", input)
                    .await?;
                let found = out["Responses"][table]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                // In the order of the keys, with null for one that has no item.
                let items: Vec<Value> = keys
                    .iter()
                    .map(|key| {
                        found
                            .iter()
                            .find(|i| {
                                key.as_object()
                                    .is_some_and(|k| k.iter().all(|(n, v)| i[n] == *v))
                            })
                            .map_or(Value::Null, item)
                    })
                    .collect();
                data.insert(table.clone(), json!(items));
                unprocessed.insert(table.clone(), json!([]));
                continue;
            }
            let entries = entries.as_array().cloned().unwrap_or_default();
            let writes: Vec<Value> = entries
                .iter()
                .map(|e| match op {
                    "BatchPutItem" => json!({"PutRequest": {"Item": e}}),
                    _ => json!({"DeleteRequest": {"Key": e}}),
                })
                .collect();
            let input = json!({"RequestItems": {table: writes}});
            self.table_call(ctx, api, source, "BatchWriteItem", input)
                .await?;
            data.insert(table.clone(), entries.iter().map(item).collect());
            unprocessed.insert(table.clone(), json!([]));
        }
        let member = match op {
            "BatchGetItem" => "unprocessedKeys",
            _ => "unprocessedItems",
        };
        Ok(json!({"data": data, member: unprocessed}))
    }
}
