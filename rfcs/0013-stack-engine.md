# RFC 0013: Stack engine for CloudFormation and ARM deployments (W2.7)

- Status: accepted; migration steps 1 to 6 implemented (the SAM transform: docs/decisions/0078)
- Author: Sangamesh patil
- Affects: new `engines/stack`; new `services/aws/cloudformation`; `services/azure/arm`
  (deployments); `mcle-sdk` only through `Invoker` (RFC 0012). DESIGN §12.3, §17.6.

## Motivation

CDK, SAM, `aws cloudformation deploy` and `az deployment` all need server-side templates.
CloudFormation is absent. An ARM deployment with resources answers `200` and creates nothing;
W0.4 turns that into an error, and this replaces the error.

## Design

### Engine

`engines/stack` knows a graph of named resources, not template languages or clouds.

```rust
pub struct ResourceDecl {
    pub logical_id: String,
    pub type_name: String,
    pub properties: Value,            // may hold unresolved expressions
    pub depends_on: Vec<String>,      // explicit plus references found by the facade
    pub deletion: DeletionPolicy,     // Delete | Retain | Snapshot
}
pub struct Physical { pub id: String, pub attributes: Value, pub rollback: Value }

pub enum Impact { NoChange, InPlace, Replace }
pub enum Progress { Done(Physical), Wait { after: time::Duration, state: Value } }

#[async_trait::async_trait]
pub trait ResourceProvider: Send + Sync {
    /// Rejects unknown or unsupported properties, before anything is created.
    fn validate(&self, properties: &Value) -> Result<(), StackError>;
    fn impact(&self, old: &Value, new: &Value) -> Impact;
    async fn create(&self, cx: &StackCx, props: Value) -> Result<Progress, StackError>;
    async fn update(&self, cx: &StackCx, current: &Physical, props: Value) -> Result<Progress, StackError>;
    async fn delete(&self, cx: &StackCx, current: &Physical) -> Result<Progress, StackError>;
    async fn resume(&self, cx: &StackCx, state: Value) -> Result<Progress, StackError>;
}

pub trait Template: Send + Sync {
    fn resources(&self) -> Vec<ResourceDecl>;
    /// Resolves expressions once the referenced resources exist.
    fn resolve(&self, v: &Value, done: &BTreeMap<String, Physical>) -> Result<Value, StackError>;
    fn outputs(&self, done: &BTreeMap<String, Physical>) -> Result<Value, StackError>;
}

pub enum OnFailure { Rollback, Delete, Keep }

impl StackEngine {
    pub fn plan(&self, sb: &SandboxId, stack: &str, t: &dyn Template) -> Result<ChangeSet, StackError>;
    pub fn execute(&self, sb: &SandboxId, cs: &str, on_failure: OnFailure) -> Result<(), StackError>;
    pub fn delete(&self, sb: &SandboxId, stack: &str, retain: &[String]) -> Result<(), StackError>;
    pub fn events(&self, sb: &SandboxId, stack: &str) -> Vec<StackEvent>;
    pub fn register(&self, type_name: &str, provider: Arc<dyn ResourceProvider>);
}
```

`StackCx` carries the sandbox, scope, principal, stack and logical IDs and the `Invoker`.
Providers live in the facade crate (`services/aws/cloudformation/src/types/sqs.rs`) and translate
properties into `InternalCall`s. They never depend on another service crate and never write to
another engine directly, so every resource appears in the coverage report and passes IAM and
faults. Level L1 operations used by a stack fail `--strict` in the same way as direct calls.

Independent resources run concurrently (cap 10). Creation order, physical name suffixes and IDs
derive from `SHA-256(stack id, logical id, generation)`; events use `Host::clock`.

As implemented, the shapes differ from the sketch above:

- A facade gives `StackEngine::new` a `Loader` that turns a stored `Stack` back into a
  `Template`, so an operation can resume from state alone. `Template` also has `references`,
  `imports` and an async `expand` (for dynamic references, which are never stored).
- `update` and `delete` get the previously applied properties, `validate` runs again on resolved
  properties, and `Progress::Wait` and `StackError` can name a resource that already exists so a
  rollback deletes it.
- Operations are `create`, `update`, `delete`, `continue_rollback`, `cancel` and
  `execute_change_set`; `plan` returns the changes and the facade stores the change set.
  Settled state is read with `get`, and `resume_pending` restarts interrupted operations when a
  facade is next called.
- A call that was in flight at a restart is issued again with `StackCx::resumed` set, which is
  what lets a provider adopt the resource it finds rather than fail or take over a stranger's.

### Unsupported input fails

Before any resource is touched, the facade validates every resource (all conditions applied):

- An unknown `Type` fails the whole request: CloudFormation returns `ValidationError:
  Unrecognized resource types: [...]` listing all of them; ARM returns `400
  InvalidTemplateDeployment` `[VERIFY codes]`.
- An unsupported property, intrinsic, template function or `Transform` fails the same way.
- Nothing is skipped, stubbed or reported complete without an operation behind it. The only
  no-op type is `AWS::CDK::Metadata`, listed by name in the service page.
- For ARM, a route that would land on the generic `Resources` handler in `services/azure/arm`
  counts as unsupported: that handler would store any body and look like success.

### Change sets and rollback

A change set stores the template, parameters and a diff (`Add`, `Modify`, `Remove`, with
`Replacement` from `impact`). It is computed without calling anything. Executing it after the
stack changed fails. `CreateStack`/`UpdateStack` are plan plus execute. ARM `what-if` renders the
same diff.

CloudFormation: on create failure, delete what was created (`ROLLBACK_COMPLETE`, or keep with
`DisableRollback`). On update failure, restore from `Physical.rollback` in reverse order
(`UPDATE_ROLLBACK_COMPLETE`); replacements create the new resource first and delete the old one
only after success. A failing rollback ends in `*_ROLLBACK_FAILED`, and `ContinueUpdateRollback`
retries it. ARM does not roll back: it stops, reports the failed operations, and honours
`onErrorDeployment` only if implemented, rejecting it otherwise. ARM `Complete` mode deletes
undeclared resources in the group and needs its own test.

### CloudFormation scope

JSON and YAML; parameters, mappings, conditions, outputs, exports and `ImportValue`; `Ref`,
`Fn::GetAtt`, `Sub`, `Join`, `Select`, `Split`, `FindInMap`, `If`, `Equals`, `And`, `Or`, `Not`,
`Base64`, `GetAZs`, `Cidr`; pseudo parameters; `{{resolve:ssm:...}}` and
`{{resolve:secretsmanager:...}}`; nested stacks; custom resources (`Custom::*`) through a local
function, answering to a one-time response URL on MCLE's own endpoint.

First types: S3 bucket and policy, SQS queue and policy, SNS topic and subscription, DynamoDB
table, IAM role, policy and instance profile, Lambda function, permission, version, alias and
event source mapping, log group, SSM parameter, Secrets Manager secret, KMS key and alias,
EventBridge bus and rule, ECR repository.

CDK needs the bootstrap stack (bucket, repository, roles, version parameter) to deploy through
this same path. SAM needs the `AWS::Serverless-2016-10-31` transform (step 6).

### ARM

`Microsoft.Resources/deployments` at resource group scope: `validate`, `whatIf`, create, get,
list operations, cancel, delete (history only). Functions include `parameters`, `variables`,
`concat`, `format`, `resourceGroup`, `subscription`, `resourceId`, `reference`, `uniqueString`,
`copy`, `condition`, `dependsOn` and nested deployments. Each resource is a `CallTarget::Rest`
PUT with its `apiVersion`; long-running operations are polled. Bicep is compiled to ARM JSON by
the client's own tool; MCLE accepts JSON only.

### Persistence

Stacks, templates, change sets, physical resources and events are `StateStore` namespaces
`stack-*`. The engine stores state before each provider call. After import or restart, an
in-progress stack continues from its last step; providers must treat "already exists, owned by
this stack" as success.

### Security

- No egress: `TemplateURL` and nested templates are read from MCLE's own object store only;
  custom resource `ServiceToken` must be a local function or topic.
- The caller's principal (or the stack's `RoleARN`, with `iam:PassRole` checked) is used for
  every call, so a stack cannot do more than its caller.
- Limits (`[VERIFY]`): 51,200 bytes inline, 1 MiB by URL, 500 resources, nesting 5, expression
  depth 64, YAML alias expansion bounded, `depth` 16 across custom resources that start stacks.

## Testing

No Docker or egress. Engine tests with fake providers: cycles, failure at each step, rollback,
change sets, resume. SDK tests with boto3 `cloudformation` (waiters) and
`azure-mgmt-resource`. CLI tests for `cdk deploy` and `sam deploy` only if the toolchain can be
pinned offline `[VERIFY]`; until then they are manual. IAM allow and deny under `enforce`.
Terraform: `aws_cloudformation_stack`, `azurerm_resource_group_template_deployment`.

As implemented:

- The supported types, properties and functions are listed in
  `docs/services/cloudformation.md` and `docs/services/arm-deployments.md`, which replace the
  lists above. `AWS::Events::EventBus` is not supported: MCLE has no `CreateEventBus`.
  `Fn::Cidr` is not supported.
- CDK was checked by hand, not in CI. Its Node custom resources (`autoDeleteObjects`, bucket
  notifications) do not run.
- The CloudFormation response URL is plain HTTP when MCLE is, unlike AWS.
- ARM `what-if` reports `Create`, `Deploy` and `Delete`; it does not compare properties.
- An ARM resource type is supported only if a service of its own handles it: a list, not
  the generic handler. A redeploy of a name replaces its history and `PUT`s every resource.
- The ARM error codes remain `[VERIFY]`.
- The limits are those on the two service pages. They differ from the ones above: a sandbox
  holds 500 stacks, and both facades bound nesting depth and expanded size.

## Alternatives

- **Write records straight into engines:** faster, but skips validation, IAM and coverage.
- **Skip unknown types with a warning:** violates principle 7.
- **Generate providers from the CloudFormation resource schemas:** shapes only, not the property
  mapping; schema licence unchecked. Revisit after 20 hand-written types.

## Migration

1. Engine with fake providers (after RFC 0012 PR 1). *Accept:* failure rollback and change set
   tests; snapshot resume.
2. CloudFormation API, JSON templates, S3/SQS/SNS/DynamoDB/IAM. *Accept:* boto3 create, update,
   delete with waiters; unknown type creates nothing.
3. YAML, intrinsics, Lambda family, custom resources. *Accept:* API → function → table stack.
4. CDK bootstrap and deploy. *Accept:* a synthesized CDK template deploys under `--strict=L2`.
5. ARM deployments, replacing the W0.4 error. *Accept:* the storage account from defect 4
   exists after deployment; unknown type returns 400 and creates nothing.
6. SAM transform.

## Open questions

1. **YAML crate:** resolved, `saphyr-parser` (DESIGN §20).
2. **Vendoring ARM `deployments.json`:** resolved, vendored (decision 0047).
3. **Termination protection, stack sets, drift detection.** *Recommend* termination protection
   in PR 2; reject the other two as not implemented.
4. **A supported type with a partly supported property set:** fail or warn? *Recommend* fail.
