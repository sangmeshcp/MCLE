# 0089 — X-Ray, IAM Identity Center, App Runner, Glue, Athena and Redshift

DESIGN.md §12.3 names these AWS services. Each is a new crate with a custom facade, specs from
`aws/api-models-aws` (Apache-2.0, pinned in `specs/specs.lock`) and no new dependency.

- **X-Ray** (L2) uses the telemetry engine, so accepted segments are also exported over OTLP.
  Filter expressions cover the common keywords; anything else is rejected, not ignored.
- **IAM Identity Center** (`sso-admin`, `identitystore`; L2) is two services, as AWS signs them
  differently. Account assignments report their asynchronous status. There is no sign-in portal,
  and permission sets do not create roles that can be assumed.
- **App Runner** (L2) is a control plane: no image is pulled and no container runs.
- **Glue and Athena** (L1) keep definitions. `StartQueryExecution`, `StartCrawler` and
  `StartJobRun` answer `NotImplementedException`: an invented result would be worse than none.
- **Athena speaks two protocols.** Its model moved to `restJson1`, while released SDKs and the
  Terraform provider still send `awsJson1_1`, so the older model is vendored next to the new one.
- **Redshift** (L1) is the provisioned control plane. Redshift Serverless is not built.
  `IamRoles` is refused: its list members have their own name on the wire, which a permission
  template cannot address, so `iam:PassRole` could not be checked.

Tag calls in Glue, Athena and Redshift accept an ARN with an empty account id, which the
Terraform provider sends when it is told to skip the account lookup.

## [VERIFY]

Not confirmed against AWS:

- X-Ray: `ErrorCode` strings of unprocessed segments; unknown ids listed as unprocessed by
  `BatchGetTraces`; `HasFault` and `HasError` matching any segment of a trace; independently sent
  subsegments nested under their parent; `TimeRangeType` defaults; the error for a duplicate
  sampling rule; `GetGroups` leaving out `Default`; no maximum time window on summaries.
- Identity Center: the quota of 20 managed policies; `UpdateUser` attribute paths; which
  resources permission set actions are authorized on.
- App Runner: auto scaling configurations report lower-case `active`, which the Terraform
  provider waits for; `ResourceNotFoundException` as status 400; how long operations take.
- Glue: default `GlueVersion` and `Timeout` of a job; error codes of the refused calls.
- Redshift: the default parameter values and the set of node types; lower-casing of names; the
  status a cluster reports right after `CreateCluster`; `AvailabilityZoneRelocationStatus` and
  `MultiAZ` strings.
