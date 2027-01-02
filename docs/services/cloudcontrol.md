# Cloud Control API

The `cloudcontrol` service creates, reads, changes and deletes resources by their CloudFormation
type. It uses the resource handlers of MCLE's CloudFormation and calls each service as the
requester, so what it makes is visible to that service's own API, and what those APIs make is
visible to it. No stack is created.

## Types

| Type | Identifier |
|---|---|
| `AWS::S3::Bucket` | bucket name |
| `AWS::SQS::Queue` | queue URL |
| `AWS::SNS::Topic` | topic ARN |
| `AWS::DynamoDB::Table` | table name |
| `AWS::Lambda::Function` | function name |
| `AWS::IAM::Role` | role name |
| `AWS::IAM::ManagedPolicy` | policy ARN |
| `AWS::Logs::LogGroup` | log group name |
| `AWS::SSM::Parameter` | parameter name (`String` and `StringList`) |
| `AWS::SecretsManager::Secret` | secret ARN |
| `AWS::KMS::Key` | key id |
| `AWS::Events::Rule` | rule ARN (default bus) |
| `AWS::ECR::Repository` | repository name |

Any other type answers `UnsupportedActionException`. `AWS::IAM::Policy` is not one of them:
Cloud Control does not provision it on AWS either.

## What works

- `CreateResource`, `UpdateResource` (JSON Patch), `DeleteResource`, `GetResource`,
  `ListResources`, and the request operations, with `ClientToken` idempotency.
- A change that would replace the resource, or writes a read-only property, fails with
  `NotUpdatable`.

## Differences

- `GetResource` reports the properties that CloudFormation in MCLE can also write. Settings it
  cannot express (lifecycle transitions, an EventBridge notification on a bucket) are left out,
  and write-only ones (a function's code, a secret's value) are never returned.
- What a CloudFormation stack cannot change here fails the same way: removing queue, topic,
  table or log group tags, changing role, key, secret or repository tags, or the document of a
  managed policy.
- `RoleArn`, `TypeVersionId` and the `ResourceModel` filter of `ListResources` are refused.
