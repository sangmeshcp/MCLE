# CloudFormation

MCLE deploys JSON templates. Every resource is created, changed and deleted through the same
operations a client would call, so IAM, faults and the coverage report apply to them. See
[RFC 0013](../../rfcs/0013-stack-engine.md).

Nothing is skipped. A resource type, property, intrinsic function, attribute, parameter type,
argument or template section that is not listed here fails the request before anything is
created.

## Operations

Create, update and delete stacks, with `OnFailure`, `DisableRollback`, rollback, update
rollback, `ContinueUpdateRollback` (with `ResourcesToSkip`), `CancelUpdateStack`,
`RetainResources` and termination protection; change sets; stacks, resources, events, exports
and imports; `GetTemplate`, `GetTemplateSummary` and `ValidateTemplate`. `TemplateURL` must
name an object in MCLE's own S3; no other address is fetched.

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

## Resource types

A property marked "replaces" cannot change in place: the new resource is created before the
old one is deleted.

<!-- types -->
| Type | Properties | `Fn::GetAtt` |
|---|---|---|
| `AWS::S3::Bucket` | `BucketName` (replaces), `AccessControl: Private`, `BucketEncryption{ServerSideEncryptionConfiguration[{ServerSideEncryptionByDefault{SSEAlgorithm: AES256\|aws:kms\|aws:kms:dsse, KMSMasterKeyID}, BucketKeyEnabled}]}`, `VersioningConfiguration{Status: Enabled\|Suspended}`, `PublicAccessBlockConfiguration{BlockPublicAcls, BlockPublicPolicy, IgnorePublicAcls, RestrictPublicBuckets}`, `LifecycleConfiguration{Rules[{Id, Status: Enabled\|Disabled, Prefix, ExpirationInDays, ExpiredObjectDeleteMarker, NoncurrentVersionExpiration{NoncurrentDays}, NoncurrentVersionExpirationInDays, AbortIncompleteMultipartUpload{DaysAfterInitiation}}]}`, `OwnershipControls{Rules[{ObjectOwnership: BucketOwnerEnforced\|BucketOwnerPreferred\|ObjectWriter}]}`, `CorsConfiguration{CorsRules[{Id, AllowedHeaders[], AllowedMethods[], AllowedOrigins[], ExposedHeaders[], MaxAge}]}`, `Tags[{Key, Value}]` | `Arn`, `DomainName`, `RegionalDomainName`, `DualStackDomainName` |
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
| `AWS::CDK::Metadata` | any (records nothing) | |
<!-- /types -->

## Differences from AWS

- Changing only a stack's tags does not reach resources that are not otherwise updated.
- Removing a tag fails for SQS queues, SNS topics and DynamoDB tables, and changing the tags
  of an IAM role fails: MCLE does not have the operations.
- Changing the document of an `AWS::IAM::ManagedPolicy` fails: MCLE has no policy versions.
- `TimeoutInMinutes` is accepted; stacks here finish far sooner.
- Not implemented: stack sets, drift detection, stack policies, `RollbackStack`, resource
  import, notification ARNs, rollback triggers.
