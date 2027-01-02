# Audit, compliance and resource management

## CloudTrail

Trails and event data stores are control-plane resources: MCLE keeps them, checks what they refer
to and reports them back. It records and delivers no events.

- Trails: create, read, update and delete, with the account's limit of 5 per region. The S3
  bucket, and any SNS topic, CloudWatch log group, IAM role and KMS key a trail names, must
  exist. The bucket policy is not checked.
- A multi-region trail is seen from every region and changed only from its home region.
- Basic and advanced event selectors and Insights selectors are validated and stored.
  `StartLogging` and `StopLogging` set the status `GetTrailStatus` reports; it never reports a
  delivery.
- Event data stores: create, update, delete with termination protection, restore within 7 days,
  start and stop ingestion. They hold no events, and queries are not implemented.
- `LookupEvents` is not implemented. Use `GET /_mcle/requests` to see the calls MCLE has handled.

## Config

- One configuration recorder and one delivery channel per account and region, retention
  configuration, aggregators, aggregation authorizations and tags.
- The recorder records nothing of MCLE's own resources and nothing is delivered; its status stays
  `Pending`.
- `PutResourceConfig` keeps configuration items of custom resource types, read back with
  `GetResourceConfigHistory`, `ListDiscoveredResources` and `BatchGetResourceConfig`.
- Rules are stored. A custom Lambda rule with a `ScheduledNotification` trigger is evaluated when
  `StartConfigRulesEvaluation` is called: its function is invoked with a result token and reports
  with `PutEvaluations`. No other rule is evaluated, and its compliance is `INSUFFICIENT_DATA`.
- Conformance packs, organization rules, remediation and advanced queries are not implemented.

## Resource Groups

Groups with a tag query list their members through the Resource Groups Tagging API, so they
see the tagged resources of the services that API covers; other resource types are reported as
`RESOURCE_TYPE_NOT_SUPPORTED`. Service configurations are stored without effect.
CloudFormation stack queries, `GroupResources` and tag sync tasks are not implemented.

## Resource Access Manager

Resource shares with principal and resource associations, invitations between accounts of one
sandbox (accept and reject), customer managed permissions and tags. A share grants no access:
no other service reads it. Accounts do not see shares made to their organization or
organizational unit, and AWS managed permissions are not provided.

## Cloud Asset Inventory (Google Cloud)

`searchAllResources` and `assets.list` read one project's resources through each service's own
list method, as the caller, so nothing is copied and nothing is stale. Under IAM enforcement the
caller needs the list permission of each type as well as `cloudasset.*`.

Asset types: Pub/Sub topics and subscriptions, Cloud Storage buckets, secrets, service accounts,
Compute Engine networks, subnetworks, firewalls, addresses, instances and disks, DNS zones,
BigQuery datasets, Filestore instances, Batch jobs, CA pools and Service Directory namespaces.
Other resources are not listed.

A query is words and `field:value` or `field=value` terms joined by `AND`, on `name`,
`displayName`, `description`, `location`, `state`, `project`, `assetType` and `labels`; a value
may end in `*`. Anything else is refused.

## OCI Search

`SearchResources` finds VCNs, subnets, instances, volumes, function applications, streams,
vaults, notification topics, log groups, OKE clusters, load balancers, Autonomous Databases,
file systems and mount targets, through each service's list operation as the caller, so a
compartment the caller may not list is left out. A structured query is
`query <types|all> resources [where <condition> && ...]`, with `=`, `!=` or `=~` on
`compartmentId`, `displayName`, `lifecycleState`, `identifier` and `freeformTags.key` or
`.value`. `||`, sorting and other resource types are refused.

## OCI Budgets

Budgets in the root compartment and their alert rules, as records: nothing is metered, so no
spend is reported and no alert is sent.
