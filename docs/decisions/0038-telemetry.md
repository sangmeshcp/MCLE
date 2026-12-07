# 0038 — The telemetry engine and OTLP export

Date: 2026-12-07 · Status: accepted

Every cloud has logs, metrics and alarms, and most have traces. Applications under test write
to them and tests read them back, so the services need data planes, not only control planes.
The `engines/telemetry` engine owns the data; facades map each cloud's API onto it.

## Decision

- **One store per signal.** Log events in streams within groups, metric series keyed by
  namespace, name and dimensions, and spans keyed by trace. Each facade puts its scope (account
  and region, project, compartment) in front of the group or namespace, separated by
  `\u{1e}`, so clouds and accounts never share data.
- **Query languages stay in facades.** CloudWatch filter patterns, Cloud Logging filters and
  KQL differ in syntax and meaning. The engine takes predicates and ranges; each facade parses
  its own language.
- **Statistics.** Samples keep sum, count, minimum, maximum and up to 10,000 raw values, so
  percentiles are exact for test-sized data. Series keep 15 days. Buckets are aligned to the
  period.
- **Alarms.** The engine evaluates a threshold rule over the latest periods (statistic,
  periods, datapoints to alarm, comparison, missing-data treatment). Facades decide when to
  evaluate: on new data for the metric, on create and on read. There is no background timer,
  so time-based transitions (data stops arriving) show on the next read.
- **OTLP export.** Off by default. `--otlp-endpoint` posts OTLP/HTTP JSON to a collector from
  one background task with a bounded queue. Only `http://` is supported, since collectors run
  beside MCLE. No new dependencies.

## Consequences

- CloudWatch alarm actions reach SNS through the pubsub relay, so CloudWatch does not depend
  on the SNS service.
- Lambda, API Gateway and other services can write logs and metrics through the engine later
  without facade changes.
- GCP Logging, Monitoring and Trace, Azure Monitor and Log Analytics, OCI Logging and
  Monitoring and IBM Logs and Monitoring map onto the same engine.
