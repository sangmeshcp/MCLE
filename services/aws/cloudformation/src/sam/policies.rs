//! SAM policy templates. The statements follow `policy_templates.json` of
//! aws/serverless-application-model.

use serde_json::{json, Value};

pub const PARTITION: &str = "${AWS::Partition}";

fn sub(s: String, name: &str, value: &Value) -> Value {
    let mut vars = serde_json::Map::new();
    vars.insert(name.to_string(), value.clone());
    json!({"Fn::Sub": [s, vars]})
}

/// An ARN in the stack's own account and region that ends in the parameter.
fn local(service: &str, tail: &str, name: &str, value: &Value) -> Value {
    sub(
        format!("arn:{PARTITION}:{service}:${{AWS::Region}}:${{AWS::AccountId}}:{tail}"),
        name,
        value,
    )
}

fn allow(actions: &[&str], resource: Value) -> Value {
    json!({"Effect": "Allow", "Action": actions, "Resource": resource})
}

struct Template {
    name: &'static str,
    parameter: &'static str,
    statements: fn(&Value) -> Vec<Value>,
}

const DYNAMO_READ: &[&str] = &[
    "dynamodb:GetItem",
    "dynamodb:Scan",
    "dynamodb:Query",
    "dynamodb:BatchGetItem",
    "dynamodb:DescribeTable",
];
const DYNAMO_WRITE: &[&str] = &[
    "dynamodb:PutItem",
    "dynamodb:UpdateItem",
    "dynamodb:BatchWriteItem",
    "dynamodb:PartiQLInsert",
    "dynamodb:PartiQLUpdate",
];

fn table(actions: &[&str], v: &Value) -> Vec<Value> {
    vec![allow(
        actions,
        json!([
            local("dynamodb", "table/${TableName}", "TableName", v),
            local("dynamodb", "table/${TableName}/index/*", "TableName", v),
        ]),
    )]
}

fn bucket(actions: &[&str], v: &Value) -> Vec<Value> {
    vec![allow(
        actions,
        json!([
            sub(
                format!("arn:{PARTITION}:s3:::${{BucketName}}"),
                "BucketName",
                v
            ),
            sub(
                format!("arn:{PARTITION}:s3:::${{BucketName}}/*"),
                "BucketName",
                v
            ),
        ]),
    )]
}

const TEMPLATES: &[Template] = &[
    Template {
        name: "SQSPollerPolicy",
        parameter: "QueueName",
        statements: |v| {
            vec![allow(
                &[
                    "sqs:ChangeMessageVisibility",
                    "sqs:ChangeMessageVisibilityBatch",
                    "sqs:DeleteMessage",
                    "sqs:DeleteMessageBatch",
                    "sqs:GetQueueAttributes",
                    "sqs:ReceiveMessage",
                ],
                local("sqs", "${QueueName}", "QueueName", v),
            )]
        },
    },
    Template {
        name: "SQSSendMessagePolicy",
        parameter: "QueueName",
        statements: |v| {
            vec![allow(
                &["sqs:SendMessage*"],
                local("sqs", "${QueueName}", "QueueName", v),
            )]
        },
    },
    Template {
        name: "SNSPublishMessagePolicy",
        parameter: "TopicName",
        statements: |v| {
            vec![allow(
                &["sns:Publish"],
                local("sns", "${TopicName}", "TopicName", v),
            )]
        },
    },
    Template {
        name: "DynamoDBCrudPolicy",
        parameter: "TableName",
        statements: |v| {
            let mut a = DYNAMO_READ.to_vec();
            a.extend(DYNAMO_WRITE);
            a.extend([
                "dynamodb:DeleteItem",
                "dynamodb:ConditionCheckItem",
                "dynamodb:PartiQLDelete",
                "dynamodb:PartiQLSelect",
            ]);
            table(&a, v)
        },
    },
    Template {
        name: "DynamoDBReadPolicy",
        parameter: "TableName",
        statements: |v| {
            let mut a = DYNAMO_READ.to_vec();
            a.extend(["dynamodb:ConditionCheckItem", "dynamodb:PartiQLSelect"]);
            table(&a, v)
        },
    },
    Template {
        name: "DynamoDBWritePolicy",
        parameter: "TableName",
        statements: |v| {
            let mut a = DYNAMO_WRITE.to_vec();
            a.push("dynamodb:ConditionCheckItem");
            table(&a, v)
        },
    },
    Template {
        name: "S3ReadPolicy",
        parameter: "BucketName",
        statements: |v| {
            bucket(
                &[
                    "s3:GetObject",
                    "s3:ListBucket",
                    "s3:GetBucketLocation",
                    "s3:GetObjectVersion",
                    "s3:GetLifecycleConfiguration",
                ],
                v,
            )
        },
    },
    Template {
        name: "S3WritePolicy",
        parameter: "BucketName",
        statements: |v| {
            bucket(
                &[
                    "s3:PutObject",
                    "s3:PutObjectAcl",
                    "s3:PutLifecycleConfiguration",
                ],
                v,
            )
        },
    },
    Template {
        name: "S3CrudPolicy",
        parameter: "BucketName",
        statements: |v| {
            bucket(
                &[
                    "s3:GetObject",
                    "s3:ListBucket",
                    "s3:GetBucketLocation",
                    "s3:GetObjectVersion",
                    "s3:PutObject",
                    "s3:PutObjectAcl",
                    "s3:GetLifecycleConfiguration",
                    "s3:PutLifecycleConfiguration",
                    "s3:DeleteObject",
                ],
                v,
            )
        },
    },
    Template {
        name: "SSMParameterReadPolicy",
        parameter: "ParameterName",
        statements: |v| {
            vec![
                allow(&["ssm:DescribeParameters"], json!("*")),
                allow(
                    &[
                        "ssm:GetParameters",
                        "ssm:GetParameter",
                        "ssm:GetParametersByPath",
                    ],
                    local("ssm", "parameter/${ParameterName}", "ParameterName", v),
                ),
            ]
        },
    },
    Template {
        name: "AWSSecretsManagerGetSecretValuePolicy",
        parameter: "SecretArn",
        statements: |v| {
            vec![allow(
                &["secretsmanager:GetSecretValue"],
                sub("${SecretArn}".into(), "SecretArn", v),
            )]
        },
    },
    Template {
        name: "KMSDecryptPolicy",
        parameter: "KeyId",
        statements: |v| {
            vec![allow(
                &["kms:Decrypt"],
                local("kms", "key/${KeyId}", "KeyId", v),
            )]
        },
    },
    Template {
        name: "LambdaInvokePolicy",
        parameter: "FunctionName",
        statements: |v| {
            vec![allow(
                &["lambda:InvokeFunction"],
                local("lambda", "function:${FunctionName}*", "FunctionName", v),
            )]
        },
    },
    Template {
        name: "StepFunctionsExecutionPolicy",
        parameter: "StateMachineName",
        statements: |v| {
            vec![allow(
                &["states:StartExecution"],
                local(
                    "states",
                    "stateMachine:${StateMachineName}",
                    "StateMachineName",
                    v,
                ),
            )]
        },
    },
    Template {
        name: "EventBridgePutEventsPolicy",
        parameter: "EventBusName",
        statements: |v| {
            vec![allow(
                &["events:PutEvents"],
                local("events", "event-bus/${EventBusName}", "EventBusName", v),
            )]
        },
    },
    Template {
        name: "KinesisStreamReadPolicy",
        parameter: "StreamName",
        statements: |v| {
            vec![
                allow(
                    &["kinesis:ListStreams", "kinesis:DescribeLimits"],
                    local("kinesis", "stream/*", "StreamName", v),
                ),
                allow(
                    &[
                        "kinesis:DescribeStream",
                        "kinesis:DescribeStreamSummary",
                        "kinesis:GetRecords",
                        "kinesis:GetShardIterator",
                    ],
                    local("kinesis", "stream/${StreamName}", "StreamName", v),
                ),
            ]
        },
    },
    Template {
        name: "KinesisCrudPolicy",
        parameter: "StreamName",
        statements: |v| {
            vec![allow(
                &[
                    "kinesis:AddTagsToStream",
                    "kinesis:CreateStream",
                    "kinesis:DecreaseStreamRetentionPeriod",
                    "kinesis:DeleteStream",
                    "kinesis:DescribeStream",
                    "kinesis:DescribeStreamSummary",
                    "kinesis:GetShardIterator",
                    "kinesis:IncreaseStreamRetentionPeriod",
                    "kinesis:ListTagsForStream",
                    "kinesis:MergeShards",
                    "kinesis:PutRecord",
                    "kinesis:PutRecords",
                    "kinesis:SplitShard",
                    "kinesis:RemoveTagsFromStream",
                ],
                local("kinesis", "stream/${StreamName}", "StreamName", v),
            )]
        },
    },
];

/// The statements of the policy template `name`, or why it cannot be used.
pub fn expand(name: &str, parameters: &Value) -> Result<Value, String> {
    let t = TEMPLATES
        .iter()
        .find(|t| t.name == name)
        .ok_or_else(|| format!("MCLE does not support the policy template '{name}'"))?;
    let value = parameters
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get(t.parameter))
        .ok_or_else(|| format!("'{name}' takes exactly the parameter '{}'", t.parameter))?;
    Ok(json!({"Version": "2012-10-17", "Statement": (t.statements)(value)}))
}
