# 0051: Resource-scoped access in AWS, Azure, OCI and IBM Cloud

## Context

A grant scoped to one resource must allow that resource, deny its siblings, and be inherited from
its parents. Where MCLE cannot tell what a request is about, a policy that depends on it must not
allow. This records what was taken from the providers' documentation without being confirmed
against a live account, and what MCLE cannot judge.

## IBM Cloud

Unconfirmed `resourceType` values: `bucket`, `key`, `secret`, `secret-group`, `namespace`,
`resource-group`, and for resources under an instance or project the singular of the path's
collection (`environment`, `feature`, `app`). Which operations a Code Engine `serviceInstance`
(the project) and a Databases one (the deployment) cover is inferred from their paths.

Not judged, so a policy that needs them grants nothing: other attributes (`keyRing`, VPC
`instanceId` and the like), operators other than `stringEquals` and `stringMatch`, access
management tags, and time conditions. The instance of a collection call that names it in a header
(Key Protect, Secrets Manager, Object Storage bucket listing) is not known. Context-based
restrictions err the other way: what cannot be judged counts as matching.

## AWS

Operations now name their resource (`resource = "template:..."` in each `service.toml`), and the
evaluator turns it into an ARN. Only ARNs are matched; a resource MCLE cannot tell matches
`Resource: "*"` or a pattern that covers every such resource, and every `Deny` it could be.
The ARN forms follow the AWS service authorization reference as remembered, and were not
confirmed against a live account.

Judged more strictly than AWS, so a narrow grant can be refused:

- An operation on a list (`BatchGetItem`, `TransactWriteItems`, `TerminateInstances`, ECR
  `DescribeRepositories`, ELB `DescribeTargetGroups`, ECS `DescribeClusters`) is judged as on all
  of them, and `DeleteObjects` as on every key of the bucket.
- `CopyObject` and `UploadPartCopy` need `s3:PutObject` on the destination and `s3:GetObject` on
  every object: the source is named in a header the evaluator does not receive.
- Organizations and Application Auto Scaling operations, and a few create calls whose ARN holds
  an identifier the service makes up, take only `Resource: "*"`.
- Condition keys MCLE does not fill in (among them `aws:SourceIp`, `aws:SourceArn`, `s3:prefix`,
  `sts:ExternalId`) and operators it does not know: an `Allow` using one grants nothing and a
  `Deny` using one applies.

Judged only approximately: EC2 operations on more than one kind of resource (`AttachVolume`) are
judged as unknown.

Some requests need more than one permission: a copy, a DynamoDB transaction (`PutItem`,
`UpdateItem` and `DeleteItem` for any write transaction, and no `Deny` on `ConditionCheckItem`),
`kms:ReEncrypt`, and handing a role to a service. The extra ones are carried in the resource
string (`passing <service> <role> for <resource>`), which request logs and explain output show,
because the SDK gives an operation one resource. An RFC for a list of permissions per operation
would remove that.

`iam:PassRole` is checked, with `iam:PassedToService`, for roles named in a top-level parameter.
**Not checked**, because a manifest cannot reach a nested parameter: EC2 `RunInstances` and launch
templates (`IamInstanceProfile`), EventBridge `PutTargets` (`Targets[].RoleArn`), S3
`PutBucketReplication`, EKS `computeConfig.nodeRoleArn` and addon pod identity associations,
AppConfig environment monitors, Auto Scaling lifecycle hooks given at group creation, RDS
`AssociatedRoles`, SNS subscription role attributes, WAF rule statements. Nor for
`iam:AddRoleToInstanceProfile`. CloudFormation (`RoleARN` on stack and change-set operations,
`cloudformation.amazonaws.com`) and Step Functions (`roleArn` on `CreateStateMachine` and
`UpdateStateMachine`, `states.amazonaws.com`) are on other branches: each needs a
`passing … {Role…} for …` resource and its actions listed in `clouds/aws/src/compound.rs`. The
`iam:PassedToService` values were not confirmed against a live account.

## Azure

A management operation is judged on the ARM ID its path spells, up to the last resource named (an
action or a collection is judged on its parent). A data-plane operation is judged on the account
its host names (`name.vault.azure.net`, `name.queue.core.windows.net`, …) and the path inside it.

Not judged: a data-plane request to any other host (such as `localhost`) is judged on the
subscription, so only assignments there or above allow it. Service Bus and Event Hubs messaging
over AMQP is not checked against role assignments at all. A role condition MCLE cannot parse or
resolve grants nothing and lifts no deny. The ARM IDs used for data-plane scopes were not
confirmed against a live tenant.

## OCI

A resource is judged in the compartment its stored record names, found from the outermost OCID (or
bucket, table or zone name) in the request path; the request's own `compartmentId` only places
lists and creates. One MCLE cannot find is left to tenancy-wide statements. A policy reaches the
compartment it is attached to and those below, and `compartment a:b` names a path from there.

Not judged: operations that name their resource only in the body (KMS crypto operations, secret
bundles by name) are judged on the request's compartment, which is the tenancy when none is sent.
Moving a resource asks for permission on its current compartment only. `target.<type>.id` and
`.name` are known for the types in the path; other `target.*` variables make a condition false.
The variable names were not all confirmed against OCI's policy reference.

## Names that two resources hold

The evaluator sees an id or a name, not the header, host or region that tells two resources apart,
so a lookup that matches several of them must not pick one.

- IBM: a key ring id is unique only within its instance. With two holders the instance, resource
  group and region are unknown, and a create takes nothing from an existing record.
- Azure: creates refuse a globally unique name (below), so this is left to names Azure does not
  keep unique across the world, such as Event Grid topics. An allow has to cover every candidate;
  a deny assignment on any one applies.
- OCI: a bucket is matched on namespace and name, and only among records that have a compartment.
- AWS: a secret name or KMS alias is matched within the request's account and region.
- GCP: parents are recorded under exact names; nothing is matched by a partial one.

## OCI deny statements

Confirmed in Oracle's documentation (`Content/Identity/policysyntax/denypolicies.htm`): the
syntax is that of allow with `deny`; a deny takes precedence over any allow; denying a verb
leaves the verbs below it (denying `manage` does not block `inspect`, denying `inspect` blocks
all four); members of the default domain's `Administrators` group are exempt; and the feature is
off until a tenancy administrator enables it in the Console, permanently.

Choices and what could not be confirmed:

- **Enabling.** There is no documented API to enable deny policies, so MCLE treats them as
  enabled and enforces every deny statement it stores. A tenancy that has not enabled them would
  refuse such a statement; MCLE accepts it. The default policy OCI creates on enabling is not
  added.
- **Refusals.** The messages for a statement that does not parse (`400 InvalidParameter`) come
  from a third-party report of a real tenancy, not from Oracle. MCLE checks syntax and verbs, not
  resource types or permission names, for want of a full catalogue: OCI refuses an unknown
  resource type, MCLE stores it.
- **Unknown values.** A variable MCLE cannot resolve, and the operators `in`, `before`, `after`
  and `between`, leave a condition unknown: an allow grants nothing and a deny applies. OCI would
  decline a condition whose variable does not apply to the request, so MCLE can deny more than OCI.
  A tag missing from a known resource is absent, not unknown.
- **Resource types.** MCLE reads a type off each permission name, which is not always OCI's.
  Known differences are aliased; a `*-family` MCLE does not know reaches every type. The list of
  family members used for denies is MCLE's reading of the names, not Oracle's.
- **Placement.** A deny naming a compartment also applies to a resource MCLE cannot place.
- A deny on `any-user` or `any-group` with `target.policy.type` also stops policy writes by
  everyone but administrators, since MCLE does not resolve that variable.

## Azure names that are unique worldwide

A sandbox refuses a second holder of a name for storage accounts, Key Vault vaults, Cosmos DB and
App Configuration accounts, Service Bus and Event Hubs namespaces (one domain, so one set of
names), SQL and PostgreSQL flexible servers, Redis, web and function apps, API Management services
and Cognitive Services custom subdomains. Soft-deleted vaults and API Management services keep
their names, as do the subdomains of soft-deleted Cognitive Services accounts.

- The error codes were not confirmed against a real subscription, apart from
  `VaultAlreadyExists`, and are from memory: `StorageAccountAlreadyTaken`, `NameUnavailable`,
  `NameAlreadyExists`, `ServerNameAlreadyExists`, `NameNotAvailable`, `ServiceAlreadyExists`,
  `CustomDomainInUse`, `BadRequest` (Cosmos) and `Conflict` (namespaces, web apps).
- checkNameAvailability agrees where MCLE implements it (storage, Key Vault, App Configuration,
  web, Cosmos `CheckNameExists`). The SQL, Redis, Service Bus, PostgreSQL and API Management
  ones remain unimplemented.
- Two creates of one name at the same moment can both succeed: the check and the write are not one
  step.
- Names unique only within a region (Event Grid topics and domains) are not checked.
