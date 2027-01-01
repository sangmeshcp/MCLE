# CloudFormation

MCLE deploys JSON and YAML templates. Every resource is created, changed and deleted through the same
operations a client would call, so IAM, faults and the coverage report apply to them. See
[RFC 0013](../../rfcs/0013-stack-engine.md).

Nothing is skipped. A resource type, property, intrinsic function, attribute, parameter type,
argument or template section that is not listed here fails the request before anything is
created.

## SAM templates

`Transform: AWS::Serverless-2016-10-31` is expanded into the resource types below, under the logical
ids SAM uses. `CreateStack` and `UpdateStack` need `CAPABILITY_AUTO_EXPAND`; change sets do not.
`GetTemplate` returns the expanded template unless `TemplateStage` is `Original`.

| Serverless type | Supported |
|---|---|
| `Function` | code from `InlineCode`, an `s3://` `CodeUri` or `ImageUri`; `Policies` (managed names and ARNs, inline, the common policy templates); `AutoPublishAlias`; `Tracing`; `DeadLetterQueue`; events `Api`, `HttpApi`, `SQS`, `SNS`, `S3`, `Schedule`, `EventBridgeRule`, `DynamoDB`, `Kinesis` |
| `Api` | `StageName`, `Name`, `DefinitionBody`, `Cors`, `Variables`, `BinaryMediaTypes`, `EndpointConfiguration`, `Description`, `Tags` |
| `HttpApi` | `StageName`, `Name`, `DefinitionBody`, `CorsConfiguration`, `StageVariables`, `Description`, `Tags` |
| `SimpleTable` | `PrimaryKey`, `ProvisionedThroughput`, `TableName`, `Tags` |
| `StateMachine` | `Definition`, `DefinitionSubstitutions`, `Role` or `Policies`, `Type`, `Name`, `Tags`, events `Schedule` and `EventBridgeRule` |

`LayerVersion` needs an S3 `ContentUri`; layers work on the python and nodejs runtimes, and their
files are laid out in the function's directory rather than in `/opt`.

`Globals` covers `Function`, `Api`, `HttpApi` and `SimpleTable`. Anything else fails the request:
`Application`, `Connector`, `GraphQLApi`,
`DeploymentPreference`, provisioned concurrency, API authorizers, a local `CodeUri` (run
`sam package` first) and other properties. `aws cloudformation deploy` and `sam deploy` were not
run against it.

## Operations

Create, update and delete stacks, with `OnFailure`, `DisableRollback`, rollback, update
rollback, `ContinueUpdateRollback` (with `ResourcesToSkip`), `CancelUpdateStack`,
`RetainResources` and termination protection; change sets; stacks, resources, events, exports
and imports; `GetTemplate`, `GetTemplateSummary` and `ValidateTemplate`. `TemplateURL` must
name an object in MCLE's own S3; no other address is fetched.

YAML is read with the short intrinsic tags (`!Ref`, `!GetAtt`, ...). Anchors, aliases,
duplicate keys, other tags and more than one document are rejected.

## IAM

Resources are created as the caller, so a stack can do nothing its caller cannot. With
`RoleARN`, they are created as that role: the caller needs `iam:PassRole` on it
(`iam:PassedToService` is `cloudformation.amazonaws.com`), and the role must trust
CloudFormation. As in AWS, later operations on the stack keep using the role without asking
for `iam:PassRole` again.

## Template language

- Sections: `AWSTemplateFormatVersion`, `Description`, `Metadata`, `Parameters`, `Mappings`,
  `Conditions`, `Rules`, `Resources`, `Outputs`.
- Resource attributes: `Type`, `Properties`, `DependsOn`, `Condition`, `Metadata`,
  `DeletionPolicy` (`Delete`, `Retain`, `RetainExceptOnCreate`), `UpdateReplacePolicy`
  (`Delete`, `Retain`).
- Parameter types: `String`, `Number`, `List<Number>`, `CommaDelimitedList`,
  `AWS::SSM::Parameter::Value<String>`. `AllowedPattern` supports literals, `.`, character
  classes and quantifiers.
- Functions: `Ref`, `Fn::GetAtt`, `Fn::Sub`, `Fn::Join`, `Fn::Select`, `Fn::Split`,
  `Fn::GetAZs`, `Fn::Base64`, `Fn::FindInMap`, `Fn::If`, `Fn::ImportValue`; in conditions and
  rules `Fn::Equals`, `Fn::Not`, `Fn::And`, `Fn::Or`, `Fn::Contains`, `Condition`.
- Pseudo parameters: `AWS::AccountId`, `AWS::Region`, `AWS::Partition`, `AWS::URLSuffix`,
  `AWS::StackId`, `AWS::StackName`, `AWS::NotificationARNs`, `AWS::NoValue`.
- Dynamic references: `{{resolve:ssm:…}}` and `{{resolve:secretsmanager:…}}` (`SecretString`
  only). They are read with the stack's principal just before each resource call; the
  template and the stored properties keep the reference.

## Custom resources and nested stacks

A custom resource's `ServiceToken` is a Lambda function or SNS topic of the same account and
region. The handler answers with a `PUT` to the event's `ResponseURL`, a one-time URL on
MCLE's own endpoint; the request needs no credentials. The URL has MCLE's scheme and port,
so a handler must honour them: the `cfnresponse` modules that AWS adds to `ZipFile` code are
not provided, and Node helpers that always use HTTPS on port 443 (including several that CDK
bundles) cannot answer a plain HTTP MCLE.

The `TemplateURL` of a nested stack must name an object in MCLE's S3.

## Resource types

A property marked "replaces" cannot change in place: the new resource is created before the
old one is deleted.

<!-- types -->
| Type | Properties | `Fn::GetAtt` |
|---|---|---|
| `AWS::S3::Bucket` | `BucketName` (replaces), `AccessControl: Private`, `BucketEncryption{ServerSideEncryptionConfiguration[{ServerSideEncryptionByDefault{SSEAlgorithm: AES256\|aws:kms\|aws:kms:dsse, KMSMasterKeyID}, BucketKeyEnabled}]}`, `VersioningConfiguration{Status: Enabled\|Suspended}`, `PublicAccessBlockConfiguration{BlockPublicAcls, BlockPublicPolicy, IgnorePublicAcls, RestrictPublicBuckets}`, `LifecycleConfiguration{Rules[{Id, Status: Enabled\|Disabled, Prefix, ExpirationInDays, ExpiredObjectDeleteMarker, NoncurrentVersionExpiration{NoncurrentDays}, NoncurrentVersionExpirationInDays, AbortIncompleteMultipartUpload{DaysAfterInitiation}}]}`, `OwnershipControls{Rules[{ObjectOwnership: BucketOwnerEnforced\|BucketOwnerPreferred\|ObjectWriter}]}`, `CorsConfiguration{CorsRules[{Id, AllowedHeaders[], AllowedMethods[], AllowedOrigins[], ExposedHeaders[], MaxAge}]}`, `NotificationConfiguration{LambdaConfigurations[{Event, Function, Filter{S3Key{Rules[{Name, Value}]}}}], QueueConfigurations[{Event, Queue, Filter{S3Key{Rules[{Name, Value}]}}}], TopicConfigurations[{Event, Topic, Filter{S3Key{Rules[{Name, Value}]}}}]}`, `Tags[{Key, Value}]` | `Arn`, `DomainName`, `RegionalDomainName`, `DualStackDomainName` |
| `AWS::S3::BucketPolicy` | `Bucket` (required) (replaces), `PolicyDocument` (required) |  |
| `AWS::SQS::Queue` | `QueueName` (replaces), `FifoQueue` (replaces), `DelaySeconds`, `MaximumMessageSize`, `MessageRetentionPeriod`, `ReceiveMessageWaitTimeSeconds`, `VisibilityTimeout`, `RedrivePolicy`, `RedriveAllowPolicy`, `ContentBasedDeduplication`, `DeduplicationScope: queue\|messageGroup`, `FifoThroughputLimit: perQueue\|perMessageGroupId`, `KmsMasterKeyId`, `KmsDataKeyReusePeriodSeconds`, `SqsManagedSseEnabled`, `Tags[{Key, Value}]` | `Arn`, `QueueName`, `QueueUrl` |
| `AWS::SQS::QueuePolicy` | `Queues[]` (required), `PolicyDocument` (required) | `Id` |
| `AWS::SNS::Topic` | `TopicName` (replaces), `FifoTopic` (replaces), `DisplayName`, `ContentBasedDeduplication`, `KmsMasterKeyId`, `SignatureVersion`, `TracingConfig: PassThrough\|Active`, `Subscription[{Protocol, Endpoint}]`, `Tags[{Key, Value}]` | `TopicArn`, `TopicName` |
| `AWS::SNS::TopicPolicy` | `Topics[]` (required), `PolicyDocument` (required) | `Id` |
| `AWS::SNS::Subscription` | `TopicArn` (required) (replaces), `Protocol` (required) (replaces), `Endpoint` (replaces), `RawMessageDelivery`, `FilterPolicy`, `FilterPolicyScope: MessageAttributes\|MessageBody`, `RedrivePolicy`, `DeliveryPolicy`, `SubscriptionRoleArn` | `Arn` |
| `AWS::DynamoDB::Table` | `TableName` (replaces), `KeySchema[{AttributeName, KeyType: HASH\|RANGE}]` (required) (replaces), `AttributeDefinitions[{AttributeName, AttributeType: S\|N\|B}]`, `BillingMode: PROVISIONED\|PAY_PER_REQUEST`, `ProvisionedThroughput{ReadCapacityUnits, WriteCapacityUnits}`, `GlobalSecondaryIndexes[{IndexName, KeySchema[{AttributeName, KeyType: HASH\|RANGE}], Projection{ProjectionType: ALL\|KEYS_ONLY\|INCLUDE, NonKeyAttributes[]}, ProvisionedThroughput{ReadCapacityUnits, WriteCapacityUnits}}]`, `LocalSecondaryIndexes[{IndexName, KeySchema[{AttributeName, KeyType: HASH\|RANGE}], Projection{ProjectionType: ALL\|KEYS_ONLY\|INCLUDE, NonKeyAttributes[]}}]` (replaces), `StreamSpecification{StreamViewType: KEYS_ONLY\|NEW_IMAGE\|OLD_IMAGE\|NEW_AND_OLD_IMAGES}`, `TimeToLiveSpecification{AttributeName, Enabled}`, `PointInTimeRecoverySpecification{PointInTimeRecoveryEnabled}`, `DeletionProtectionEnabled`, `TableClass: STANDARD\|STANDARD_INFREQUENT_ACCESS`, `Tags[{Key, Value}]` | `Arn`, `StreamArn` |
| `AWS::IAM::Role` | `RoleName` (replaces), `Path` (replaces), `AssumeRolePolicyDocument` (required), `Description`, `MaxSessionDuration`, `PermissionsBoundary`, `ManagedPolicyArns[]`, `Policies[{PolicyName, PolicyDocument}]`, `Tags[{Key, Value}]` | `Arn`, `RoleId` |
| `AWS::IAM::Policy` | `PolicyName` (required), `PolicyDocument` (required), `Roles[]`, `Users[]` | `Id` |
| `AWS::IAM::ManagedPolicy` | `ManagedPolicyName` (replaces), `Path` (replaces), `Description` (replaces), `PolicyDocument` (required), `Roles[]`, `Users[]` | `PolicyArn` |
| `AWS::IAM::InstanceProfile` | `InstanceProfileName` (replaces), `Path` (replaces), `Roles[]` (required) | `Arn` |
| `AWS::Lambda::Function` | `FunctionName` (replaces), `PackageType: Zip\|Image` (replaces), `Code{ZipFile, S3Bucket, S3Key, S3ObjectVersion, ImageUri}` (required), `Role` (required), `Runtime`, `Handler`, `Description`, `Timeout`, `MemorySize`, `Environment{Variables}`, `Architectures[]`, `Layers[]`, `DeadLetterConfig{TargetArn}`, `TracingConfig{Mode: Active\|PassThrough}`, `EphemeralStorage{Size}`, `ReservedConcurrentExecutions`, `Tags[{Key, Value}]` | `Arn` |
| `AWS::Lambda::Permission` | `FunctionName` (required) (replaces), `Action` (required) (replaces), `Principal` (required) (replaces), `SourceArn` (replaces), `SourceAccount` (replaces), `PrincipalOrgID` (replaces), `EventSourceToken` (replaces), `FunctionUrlAuthType: AWS_IAM\|NONE` (replaces) | `Id` |
| `AWS::Lambda::LayerVersion` | `Content{S3Bucket, S3Key, S3ObjectVersion}` (required) (replaces), `LayerName` (replaces), `Description` (replaces), `LicenseInfo` (replaces), `CompatibleRuntimes[]` (replaces), `CompatibleArchitectures[]` (replaces) | `LayerVersionArn` |
| `AWS::Lambda::Version` | `FunctionName` (required) (replaces), `Description` (replaces), `CodeSha256` (replaces) | `Version`, `FunctionArn` |
| `AWS::Lambda::Alias` | `FunctionName` (required) (replaces), `Name` (required) (replaces), `FunctionVersion` (required), `Description` | `AliasArn` |
| `AWS::Lambda::EventSourceMapping` | `FunctionName` (required), `EventSourceArn` (required) (replaces), `StartingPosition: LATEST\|TRIM_HORIZON` (replaces), `BatchSize`, `Enabled`, `MaximumBatchingWindowInSeconds`, `FunctionResponseTypes[]`, `FilterCriteria{Filters[{Pattern}]}`, `ScalingConfig{MaximumConcurrency}` | `Id`, `EventSourceMappingArn` |
| `AWS::Logs::LogGroup` | `LogGroupName` (replaces), `RetentionInDays`, `Tags[{Key, Value}]` | `Arn` |
| `AWS::SSM::Parameter` | `Name` (replaces), `Type: String\|StringList` (required), `Value` (required), `Description`, `AllowedPattern`, `Tier: Standard\|Advanced\|Intelligent-Tiering`, `Tags` | `Type`, `Value` |
| `AWS::SecretsManager::Secret` | `Name` (replaces), `Description`, `SecretString`, `GenerateSecretString{SecretStringTemplate, GenerateStringKey, PasswordLength, ExcludeCharacters, ExcludeLowercase, ExcludeUppercase, ExcludeNumbers, ExcludePunctuation, IncludeSpace, RequireEachIncludedType}`, `KmsKeyId`, `Tags[{Key, Value}]` | `Id` |
| `AWS::KMS::Key` | `Description`, `KeyPolicy`, `KeyUsage` (replaces), `KeySpec` (replaces), `MultiRegion` (replaces), `Enabled`, `EnableKeyRotation`, `PendingWindowInDays`, `Tags[{Key, Value}]` | `Arn`, `KeyId` |
| `AWS::KMS::Alias` | `AliasName` (required) (replaces), `TargetKeyId` (required) |  |
| `AWS::Events::Rule` | `Name` (replaces), `EventBusName: default` (replaces), `Description`, `ScheduleExpression`, `EventPattern`, `State: ENABLED\|DISABLED`, `RoleArn`, `Targets[{Id, Arn, Input, InputPath, RoleArn, InputTransformer{InputPathsMap, InputTemplate}, SqsParameters{MessageGroupId}, DeadLetterConfig{Arn}, RetryPolicy{MaximumRetryAttempts, MaximumEventAgeInSeconds}}]` | `Arn` |
| `AWS::ECR::Repository` | `RepositoryName` (replaces), `ImageTagMutability: MUTABLE\|IMMUTABLE` (replaces), `ImageScanningConfiguration{ScanOnPush}` (replaces), `EncryptionConfiguration{EncryptionType: AES256\|KMS, KmsKey}` (replaces), `LifecyclePolicy{LifecyclePolicyText}`, `RepositoryPolicyText`, `EmptyOnDelete`, `Tags[{Key, Value}]` | `Arn`, `RepositoryUri` |
| `AWS::ApiGateway::RestApi` | `Name`, `Description`, `Body`, `BinaryMediaTypes[]`, `EndpointConfiguration{Types[]}`, `Tags[{Key, Value}]` | `RestApiId`, `RootResourceId` |
| `AWS::ApiGateway::Deployment` | `RestApiId` (required) (replaces), `StageName` (replaces), `Description` (replaces) | `DeploymentId` |
| `AWS::ApiGateway::Stage` | `RestApiId` (required) (replaces), `StageName` (required) (replaces), `DeploymentId` (required), `Description`, `Variables` |  |
| `AWS::ApiGatewayV2::Api` | `Name`, `ProtocolType: HTTP` (replaces), `Description`, `Body`, `CorsConfiguration{AllowOrigins[], AllowMethods[], AllowHeaders[], ExposeHeaders[], MaxAge, AllowCredentials}`, `Tags` | `ApiId`, `ApiEndpoint` |
| `AWS::ApiGatewayV2::Stage` | `ApiId` (required) (replaces), `StageName` (required) (replaces), `AutoDeploy`, `Description`, `StageVariables` |  |
| `AWS::StepFunctions::StateMachine` | `StateMachineName` (replaces), `StateMachineType: STANDARD\|EXPRESS` (replaces), `Definition`, `DefinitionString`, `DefinitionSubstitutions`, `RoleArn` (required), `Tags[{Key, Value}]` | `Arn`, `Name` |
| `AWS::CloudFormation::Stack` | `TemplateURL` (required), `Parameters`, `Tags[{Key, Value}]`, `TimeoutInMinutes` | `Outputs.*` |
| `AWS::CloudFormation::CustomResource`, `Custom::*` | `ServiceToken` (required) (replaces), `ServiceTimeout`, any | any `Data` member |
| `AWS::CDK::Metadata` | any (records nothing) | |
<!-- /types -->

## CDK

`cdk bootstrap`, `deploy`, `diff` and `destroy` work with the environment pointed at MCLE:

```sh
export AWS_ENDPOINT_URL=http://127.0.0.1:4700
export AWS_ACCESS_KEY_ID=test AWS_SECRET_ACCESS_KEY=test AWS_REGION=us-east-1
cdk bootstrap aws://000000000000/us-east-1
cdk deploy
```

Use the address rather than `localhost`, so that S3 requests are not sent to bucket
subdomains. This was checked by hand with aws-cdk 2.1151.0 and an app of a bucket, queues, a
topic, a table and a Python function from an asset; it is not part of CI. Constructs that
CDK implements with its own Node custom resources, such as `autoDeleteObjects` and bucket
notifications, fail and roll back: MCLE does not bundle the AWS SDK for Node, and their
handlers only answer over HTTPS on port 443.

## Limits

A template over any of these fails with the usual validation error before anything is created,
or, for values only known during deployment, fails that resource.

- 1 MB per template, 500 resources, values nested at most 64 deep (including YAML short forms).
- Functions may build at most 16 MB of values in one operation.
- At most 60 dynamic references in a template, and in any one resource.
- Nested stacks go 5 deep; a sandbox holds at most 500 stacks (AWS's default is 2000).

## Differences from AWS

- Changing only a stack's tags does not reach resources that are not otherwise updated.
- A nested stack is updated only when its properties change, so a changed template needs a
  new `TemplateURL`.
- Changing the tags of a secret, KMS key or ECR repository fails, as does removing a tag from
  a log group.
- Removing a tag fails for SQS queues, SNS topics and DynamoDB tables, and changing the tags
  of an IAM role fails: MCLE does not have the operations.
- Changing the document of an `AWS::IAM::ManagedPolicy` fails: MCLE has no policy versions.
- Change sets accept `ImportExistingResources` but import nothing, so a resource that already
  exists fails the deployment, and `IncludeNestedStacks` does not describe the changes inside
  a nested stack.
- `TimeoutInMinutes` is accepted; stacks here finish far sooner.
- Not implemented: stack sets, drift detection, stack policies, `RollbackStack`, resource
  import, notification ARNs, rollback triggers.

## Stack sets

Stack sets with self-managed permissions deploy real stacks, one per account and region, through
the same engine as `CreateStack`. Operations run in the background; poll
`DescribeStackSetOperation`.

- Every instance of an operation is deployed at once. The failure tolerance decides whether the
  operation is `SUCCEEDED` or `FAILED`.
- `SERVICE_MANAGED` permissions, organization targets, auto-deployment, drift detection and
  `StopStackSetOperation` are not supported.

## Type registry

`RegisterType` and the operations around it keep records only: the handler package is not read,
and a registered type cannot be used in a template.
