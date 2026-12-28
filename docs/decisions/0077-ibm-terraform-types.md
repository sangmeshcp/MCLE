# 0077: The IBM Terraform types that had no fixture

Eight of the 50 most-used `IBM-Cloud/ibm` types had none. Seven have one now. The behaviour
below was read from the provider 1.89.0 and the IBM SDKs it uses. The mirror used to test holds
no 2.x release, so the new fixtures have been run with 1.x only.

## `ibm_function_namespace` is not emulated

The provider still registers the type, in 1.89.0 and in 2.12.0, against the
`functions-base-plan` catalog plan. The service behind it is gone: IBM stopped accepting new
Cloud Functions entities and has deleted the remaining ones, in favour of Code Engine. That
rests on search results quoting IBM's runtimes page (support for existing entities ended in
October 2024) and third-party summaries; IBM's announcement itself was not read [VERIFY]. A
namespace emulated here would let a plan pass locally that cannot be applied in the cloud.

`coverage/terraform/top50.toml` still lists the type. Replacing it is the owner's call;
`ibm_code_engine_function` is the candidate.

## Kubernetes Service worker pools

- Pools are records of their cluster; workers are derived from each pool's size and zones, so a
  resize needs no bookkeeping. No VPC instance stands behind a worker.
- A cluster is created with its `default` pool, which needs a VPC, a zone with a subnet of that
  VPC and at least one worker. A pool added later may have no zone yet: IBM's client adds zones
  with a separate call.
- A cluster's only pool cannot be deleted, and at most 500 workers per zone are accepted. Both
  limits are MCLE's [VERIFY].
- The IAM actions are `containers-kubernetes.cluster.read` and `.update` [VERIFY].

## Event Streams

The provider manages topics with a Kafka admin client over `SASL_SSL` and `OAUTHBEARER`, using
the brokers in the instance's `extensions`. So there is no Event Streams service: instances and
service credentials name MCLE's Kafka listener, and the Kafka wire server gained the admin calls
the provider makes. The port is chosen at start, so the address is added when the instance is
read and is not stored. The admin REST API is not served. The broker authenticates nobody, so
topics are shared by all instances, live in the default sandbox and are not checked by IAM.

## Internet Services

`ibm/cis` publishes each zone to the DNS engine, so its records resolve although the zone stays
`pending`. Actions are `internet-svcs.zones.read`, `.update` and `.manage` [VERIFY]. A TTL of 1
(automatic) is served as 300 seconds [VERIFY]. The provider keeps the name the API returns, so an
SRV record whose configuration leaves `name` out would show a change on the next plan.

## Logs Routing

`ibm/logs-router` keeps v3 targets. `write_status` is `success` because the provider needs a
status, though nothing is routed. `region` and `managed_by` are answered only when the request
set them: the provider would otherwise plan a replacement. The operations are L1: the approved
test clients have none for v3. Actions are `logs-router.target.create`, `.read`, `.list`,
`.update` and `.delete` [VERIFY].

## Cloud Databases

`ibm_database` also reads two v4 paths, and fails on autoscaling conditions that lack `cpu`.
Both are served now. The configuration schema is returned empty.

## Note, 2026-12-28

IBM withdrew the Cloud Functions service, so the owner replaced `ibm_function_namespace` in
`coverage/terraform/top50.toml` with `ibm_code_engine_function`, which has a fixture.
