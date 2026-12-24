//! The operations other MCLE services serve, for `aws-sdk:` integrations (Step Functions) and
//! universal targets (EventBridge Scheduler). A test keeps these lists in step with the services.

use crate::targets::{lambda_call, recase, Call};
use bytes::Bytes;
use serde_json::Value;

pub struct SdkService {
    /// The name in the resource ARN.
    pub sdk: &'static str,
    /// The MCLE service.
    pub service: &'static str,
    /// The prefix of its error names.
    pub prefix: &'static str,
    pub ops: &'static [&'static str],
}

pub static SERVICES: &[SdkService] = &[
    SdkService {
        sdk: "sqs",
        service: "sqs",
        prefix: "Sqs",
        ops: &[
            "CancelMessageMoveTask",
            "ChangeMessageVisibility",
            "ChangeMessageVisibilityBatch",
            "CreateQueue",
            "DeleteMessage",
            "DeleteMessageBatch",
            "DeleteQueue",
            "GetQueueAttributes",
            "GetQueueUrl",
            "ListDeadLetterSourceQueues",
            "ListMessageMoveTasks",
            "ListQueueTags",
            "ListQueues",
            "PurgeQueue",
            "ReceiveMessage",
            "SendMessage",
            "SendMessageBatch",
            "SetQueueAttributes",
            "StartMessageMoveTask",
            "TagQueue",
        ],
    },
    SdkService {
        sdk: "sns",
        service: "sns",
        prefix: "Sns",
        ops: &[
            "ConfirmSubscription",
            "CreateTopic",
            "DeleteTopic",
            "GetSubscriptionAttributes",
            "GetTopicAttributes",
            "ListSubscriptions",
            "ListSubscriptionsByTopic",
            "ListTagsForResource",
            "ListTopics",
            "Publish",
            "PublishBatch",
            "SetSubscriptionAttributes",
            "SetTopicAttributes",
            "Subscribe",
            "TagResource",
            "Unsubscribe",
        ],
    },
    SdkService {
        sdk: "dynamodb",
        service: "dynamodb",
        prefix: "DynamoDb",
        ops: &[
            "BatchGetItem",
            "BatchWriteItem",
            "CreateTable",
            "DeleteItem",
            "DeleteTable",
            "DescribeContinuousBackups",
            "DescribeTable",
            "DescribeTimeToLive",
            "GetItem",
            "ListTables",
            "ListTagsOfResource",
            "PutItem",
            "Query",
            "Scan",
            "TagResource",
            "TransactGetItems",
            "TransactWriteItems",
            "UpdateContinuousBackups",
            "UpdateItem",
            "UpdateTable",
            "UpdateTimeToLive",
        ],
    },
    SdkService {
        sdk: "eventbridge",
        service: "events",
        prefix: "EventBridge",
        ops: &[
            "DeleteRule",
            "DescribeRule",
            "ListRules",
            "ListTagsForResource",
            "ListTargetsByRule",
            "PutEvents",
            "PutRule",
            "PutTargets",
            "RemoveTargets",
            "TagResource",
            "TestEventPattern",
        ],
    },
    SdkService {
        sdk: "secretsmanager",
        service: "secretsmanager",
        prefix: "SecretsManager",
        ops: &[
            "CreateSecret",
            "DeleteResourcePolicy",
            "DeleteSecret",
            "DescribeSecret",
            "GetResourcePolicy",
            "GetSecretValue",
            "ListSecretVersionIds",
            "ListSecrets",
            "PutResourcePolicy",
            "PutSecretValue",
            "RestoreSecret",
            "UpdateSecret",
            "UpdateSecretVersionStage",
        ],
    },
    SdkService {
        sdk: "ssm",
        service: "ssm",
        prefix: "Ssm",
        ops: &[
            "AddTagsToResource",
            "DeleteParameter",
            "DeleteParameters",
            "DescribeParameters",
            "GetParameter",
            "GetParameterHistory",
            "GetParameters",
            "GetParametersByPath",
            "LabelParameterVersion",
            "ListTagsForResource",
            "PutParameter",
            "RemoveTagsFromResource",
            "UnlabelParameterVersion",
        ],
    },
    SdkService {
        sdk: "kms",
        service: "kms",
        prefix: "Kms",
        ops: &[
            "CancelKeyDeletion",
            "CreateAlias",
            "CreateKey",
            "Decrypt",
            "DeleteAlias",
            "DeleteImportedKeyMaterial",
            "DescribeKey",
            "DisableKey",
            "DisableKeyRotation",
            "EnableKey",
            "EnableKeyRotation",
            "Encrypt",
            "GenerateDataKey",
            "GenerateDataKeyPair",
            "GenerateDataKeyPairWithoutPlaintext",
            "GenerateDataKeyWithoutPlaintext",
            "GenerateMac",
            "GenerateRandom",
            "GetKeyPolicy",
            "GetKeyRotationStatus",
            "GetParametersForImport",
            "GetPublicKey",
            "ImportKeyMaterial",
            "ListAliases",
            "ListKeyPolicies",
            "ListKeyRotations",
            "ListKeys",
            "ListResourceTags",
            "PutKeyPolicy",
            "ReEncrypt",
            "RotateKeyOnDemand",
            "ScheduleKeyDeletion",
            "Sign",
            "TagResource",
            "UntagResource",
            "UpdateAlias",
            "UpdateKeyDescription",
            "Verify",
            "VerifyMac",
        ],
    },
    SdkService {
        sdk: "lambda",
        service: "lambda",
        prefix: "Lambda",
        ops: &["Invoke"],
    },
    SdkService {
        sdk: "s3",
        service: "s3",
        prefix: "S3",
        ops: &["DeleteObject", "GetObject", "PutObject"],
    },
    SdkService {
        sdk: "sfn",
        service: "sfn",
        prefix: "Sfn",
        ops: &[
            "DescribeExecution",
            "DescribeStateMachine",
            "ListExecutions",
            "ListStateMachines",
            "SendTaskFailure",
            "SendTaskHeartbeat",
            "SendTaskSuccess",
            "StartExecution",
            "StartSyncExecution",
            "StopExecution",
        ],
    },
];

/// Query-protocol facades receive scalars as strings.
fn stringify(v: &Value) -> Value {
    match v {
        Value::Number(n) => Value::String(n.to_string()),
        Value::Bool(b) => Value::String(b.to_string()),
        Value::Array(a) => Value::Array(a.iter().map(stringify).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, v)| (k.clone(), stringify(v))).collect())
        }
        v => v.clone(),
    }
}

/// A member a service takes as a string may be given as JSON.
fn as_json_string(params: &mut Value, key: &str) {
    if let Some(v) = params.get_mut(key) {
        if !v.is_string() && !v.is_null() {
            *v = Value::String(v.to_string());
        }
    }
}

fn required(params: &Value, key: &str) -> Result<String, String> {
    params[key]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("The field \"{key}\" is required but was missing"))
}

/// The call for `api` of `service` with the parameters an SDK would send.
pub fn call(service: &SdkService, api: &str, mut params: Value) -> Result<Call, String> {
    Ok(match service.service {
        "lambda" if api == "Invoke" => {
            let mut c = lambda_call(&required(&params, "FunctionName")?, &params["Payload"]);
            if let Some(q) = params["Qualifier"].as_str() {
                c.query.push(("Qualifier".into(), q.into()));
            }
            if let Some(kind) = params["InvocationType"].as_str() {
                c.headers
                    .push(("x-amz-invocation-type".into(), kind.into()));
            }
            c
        }
        "lambda" | "s3" => {
            let (bucket, key) = (required(&params, "Bucket")?, required(&params, "Key")?);
            let mut c = Call::new("s3", api, Value::Null);
            c.path.push(("Bucket".into(), bucket));
            c.path.push(("Key".into(), key));
            if let Some(body) = params.get("Body") {
                let text = body
                    .as_str()
                    .map_or_else(|| body.to_string(), str::to_string);
                c.raw = Bytes::from(text);
            }
            if let Some(t) = params["ContentType"].as_str() {
                c.headers.push(("content-type".into(), t.into()));
            }
            c
        }
        "sns" => {
            if api == "Publish" {
                as_json_string(&mut params, "Message");
            }
            Call::new("sns", api, stringify(&params))
        }
        "sfn" => {
            as_json_string(&mut params, "Input");
            as_json_string(&mut params, "Output");
            Call::new("sfn", api, recase(&params, false))
        }
        s => {
            if api == "SendMessage" {
                as_json_string(&mut params, "MessageBody");
            }
            if api == "PutEvents" {
                for e in params["Entries"].as_array_mut().into_iter().flatten() {
                    as_json_string(e, "Detail");
                }
            }
            Call::new(s, api, params)
        }
    })
}
