# 0055 — Event connectors: choices where MCLE differs

Date: 2026-12-23 · Status: proposed

- **Time zones.** Schedules run in UTC only. The workspace has no time-zone database, and adding
  one needs approval; a named zone is rejected rather than run at the wrong hour.
- **Shared calls.** `mcle_cloud_aws::targets`, `sdkops`, `streams`, `egress` and `outbound` hold
  what schedules, pipes, state machines, delivery streams and API destinations share: the request
  for a target ARN, the role principal, reading a Kinesis stream and sending HTTP.
- **Sources.** Pipes and Firehose read through the services' own operations as their role, so
  IAM, coverage and fault injection apply. They do not reuse Lambda's event source mapping
  poller, which serves SQS only and runs inside Lambda.
- **`iam:PassRole`** also judges roles named where no manifest can see them, through IAM's
  `PassRole` operation. Google's counterpart is an internal `projects.serviceAccounts.actAs`
  operation.
- **Egress.** API destinations follow the policy of API Gateway HTTP integrations.
- **MSK.** A service learns the Kafka listener's address from the Kafka wire crate, without a
  new field in `mcle-sdk`.
- **Tagging API.** It asks each service for its resources and tags as the account, because AWS
  needs only the `tag:` permission to read; changes are made as the caller.
