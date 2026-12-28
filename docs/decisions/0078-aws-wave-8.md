# 0078: AWS, wave 8

What was still open for AWS before 0.3.0. Behaviour follows the AWS documentation and SDK
models; what could not be confirmed is marked [VERIFY].

## SAM transform

`AWS::Serverless-2016-10-31` expands inside the CloudFormation facade, before the stack
engine sees the template (RFC 0013, step 6), so every generated resource is an ordinary one.
Logical ids are the ones SAM generates. A property the transform does not handle fails the
stack and names itself. `CAPABILITY_AUTO_EXPAND` is asked for as CloudFormation asks.

Not supported: `Application`, `Connector`, `GraphQLApi`, `DeploymentPreference`,
`ProvisionedConcurrency`, API authorizers, `FunctionUrlConfig`, `EventInvokeConfig`,
`VpcConfig`, and a local `CodeUri` (package first).

- [VERIFY] the statements of each policy template.
- [VERIFY] version and deployment ids are hashed, but not the way SAM hashes them, so the
  suffixes differ from a real expansion.
- [VERIFY] the suffix of the permission logical id of an `Api` event.
- [VERIFY] the extra `Stage` stage of a REST API is what SAM does without
  `openapiVersion`.

## API Gateway

Custom domain names, base path and API mappings, VPC links, models and request validators.
Domain names and VPC links are records: the gateway serves `execute-api` hosts only, and a
`VPC_LINK` integration is still refused. Request validators are enforced on REST APIs.
HTTP API models are not implemented.

- [VERIFY] the error of `DeleteRestApi` while a domain maps to the API.
- [VERIFY] one hosted zone id is returned for regional domains in every region.
- [VERIFY] the model chosen when no model matches the request's content type.
- [VERIFY] a domain's certificate ARN is not looked up.

## EC2

`CreateKeyPair` returns a private key generated with `ring` and the RSA signer already in
`mcle-identity`. Snapshots and volumes are records. `RunInstances` refuses an unknown
`KeyName` and creates the volumes of its block device mappings.

## EC2 images, instances and VPC networking

The public images are a synthetic catalog (Amazon Linux 2023 and 2, Ubuntu 20.04 to 24.04,
Windows Server 2019 to 2025) with the vendors' owner ids and name patterns. Image ids are
made up, stable per region, and the SSM parameters under
`/aws/service/ami-amazon-linux-latest/` name the same ones.

`RunInstances` keeps accepting any well-formed `ImageId`, known or not, so that existing
configurations do not break. A known image gives the instance its root device, architecture
and block device mappings. `DescribeImages` answers `InvalidAMIID.NotFound` for an unknown id.

Registered images are kept per account and region and are not visible to other accounts,
whatever their launch permissions say. Instances change state at once. Flow logs, network
ACLs, peering connections and prefix lists are records: no traffic passes. A subnet's
association with its VPC's default network ACL is made when ACLs are next read.

- [VERIFY] the public image names, the AWS-owned CloudFront prefix list id and the list of
  instance type offerings.
- [VERIFY] the error codes for protected instances, peering state changes and in-use
  interfaces.
- [VERIFY] the value of the `default-vpc` account attribute when there is none, `none`.

## EventBridge

`PutEvents` is judged per bus, with `events:source` and `events:detail-type`, and a bus named
by ARN delivers in its owner's account and region. [VERIFY] one refused entry refuses the
whole request; AWS may fail that entry alone.

## Resource policies across accounts

A resource policy that names an account now grants callers of that account what their own
identity policies allow, for every service but STS, whose trust policies keep their rules.
An SQS queue URL of another account is judged as that account's queue.
`SQS` and `SNS` `AddPermission` write ordinary policy statements.
[VERIFY] the ids of the policy documents they create.

## KMS grants

Grants are kept by the KMS facade and read by IAM: a grant lets its grantee use the key for
the listed operations when no policy mentions the caller. An explicit deny still wins.
Constraints are refused. Grants are consistent at once, so grant tokens are never needed.

## PartiQL

Each statement becomes the item operation that does the same, so conditions, capacity,
streams and transactions are the existing ones. `SELECT` queries when the partition key is
compared with `=` and otherwise scans. IAM asks for `dynamodb:PartiQL{Select,Insert,Update,
Delete}` on the table or index of each statement; the tokenizer and the head of a statement
are in `clouds/aws` because both sides read them. `EXISTS`, `IS NULL` and `set_add` /
`set_delete` are refused.

- [VERIFY] the error codes inside `BatchExecuteStatement` responses.
- [VERIFY] `ORDER BY` is accepted on the sort key only.

## DynamoDB backups, Lambda layers and the rest

Backups are copies of a table's items; point-in-time restore takes the latest state only.
Restoring needs no permissions on the target table beyond the call's own [VERIFY].

Layers work with the process runtime for Python and Node.js: their files are laid into the
function directory, not `/opt`. Layer permissions are not implemented, and layers of other
accounts cannot be used.

Also added: CloudWatch dashboards, `GetRandomPassword`, `BatchGetSecretValue` (without
`Filters`), Logs resource policies and query definitions, `GetAccessKeyLastUsed`, the RDS
parameter lists, `GetAccessKeyInfo`, and ECR tag mutability and scanning settings. Nothing is
scanned; immutable tags are enforced on `PutImage`, not on the registry protocol.
`secretsmanager:BatchGetSecretValue` was added to the excerpted IAM catalog [VERIFY].

## Left as they were

- `DescribeScalingActivities`: MCLE never scales, so the list could only be empty.
- S3 bucket metadata configurations: no real behaviour to offer.
- `DecodeAuthorizationMessage`: MCLE issues no encoded messages.
- SSM beyond Parameter Store.
