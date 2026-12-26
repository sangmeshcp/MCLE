# 0069 — Azure and AWS depth: from stored to behaving

Date: 2026-12-26 · Status: accepted

## Context

Many Azure and AWS operations stored what they were sent (L1) or were not implemented (L0).

## Decisions

### Azure virtual machines and disks

- No machine is run. State, references and ownership are what behaves.
- Network interfaces and public IP addresses stay generic ARM resources. Compute links an
  interface to its machine; `arm` refuses to delete one in use and checks what it points at.
- A virtual machine may be created without an interface, which Azure refuses, so that machines
  stored before this change and minimal tests keep working.
- Platform image references are not checked: MCLE has no image catalogue.
- The size list is a small subset, and only the `Standard_`/`Basic_` prefix is enforced, so that
  a real size outside the list is not refused.
- `vmSizes` and the disk resize, hibernate and attach error codes follow Azure's documented
  messages where known. **[VERIFY]** against a real subscription: the codes
  `OperationNotAllowed` for disk shrink and online resize, `InvalidParameter` for a missing
  image, `NicInUse` for an interface already attached, and that `restart` of a deallocated
  machine starts it.
- `azure-mgmt-compute` and `azure-mgmt-network` are added to the SDK test requirements (floor
  `37.0.1` and `29.0.0`), as in [0044](0044-azure-management-test-sdks.md). Test-only.

### Azure Load Balancer

- Back references are computed when read, from the children and the stored interfaces, and are
  never stored.
- References are checked where given. A frontend without a subnet or public IP, and a rule
  without a frontend, are accepted, although Azure refuses them.
- Deleting a load balancer, pool or NAT rule that interfaces joined removes the membership.
- **[VERIFY]** the codes `RulesUseSameFrontendPortAndProtocol` and `PublicIPAndLBSkuDontMatch`,
  and that Azure does not refuse to delete a pool that interfaces are in.

### Azure SQL

- Firewall rules, auditing, elastic pools and failover groups are not in the vendored
  specification, so they stay generic resources.
- Replication links stay L1: none can be made, since a replica needs the data.
- Geo-backup can be disabled on any database. **[VERIFY]** whether Azure allows it outside data
  warehouses, and the code `UnsupportedDatabaseOperation` for pausing one that is not.

### Left at L1

- Consumption budgets: a budget's work is to watch spend, and there is none.
- Log Analytics `GET` queries and metadata, and Application Insights `/v2/track`, behave like
  their L2 siblings but no official SDK in the test set calls them.
- ARM subscriptions, provider get and register, and cloud metadata: fixed answers.

## Amazon ECS

- Capacity providers are records; the Auto Scaling group is not looked up, and Managed
  Instances providers are refused. A provider a cluster names cannot be deleted.
- Container instance, task set, account setting and service deployment operations stay L0:
  MCLE has no container instances and keeps no deployment history, so they would answer with
  made-up or always empty data.
- [VERIFY] The error codes of these operations, that `DeleteTaskDefinitions` reports a refused
  revision in `failures`, and that `ListTaskDefinitionFamilies` counts `ALL` by default.

## Amazon RDS, DAX and Application Auto Scaling

- A restore copies settings only. With a running database behind the engine it is refused
  rather than returning an empty one as the restored data.
- `DescribeDBParameters`, `DescribeDBClusterParameters` and `DescribeScalingActivities` stay
  L1: MCLE has no engine parameter catalogue and performs no scaling.
- [VERIFY] The wording and categories of events, `MaxRecords` limits (100 for events, 10,000
  for orderable options), the DAX `MaxResults` range, which class options are offered per
  engine, and the error codes of the refusals.
