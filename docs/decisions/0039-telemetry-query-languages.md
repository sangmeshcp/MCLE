# 0039 — Telemetry data planes on Azure, OCI and IBM

Date: 2026-12-07 · Status: accepted

Azure Monitor, OCI Logging and Monitoring, and IBM Cloud Logs and Monitoring each have their
own ingestion API and query language. Decision 0038 put the data in the telemetry engine and
the query languages in facades. This record covers the choices for these three clouds.

## Decision

- **Azure tables are shared by every workspace.** The Logs Ingestion API and Application
  Insights write rows to tables (`Custom-X` streams to `X`, telemetry envelopes to `AppRequests`,
  `AppTraces` and the other `App*` tables). Log Analytics queries read the same tables whatever
  workspace ID they name. A local emulator rarely has more than one workspace, and tests do not
  need to wire up data collection rules first.
- **Language subsets.** Each facade implements the subset that SDK samples and dashboards use,
  and returns the cloud's own error for anything else:
  - KQL: tabular operators (`where`, `project`, `extend`, `summarize … by bin()`, `top`,
    `sort`, `take`, `distinct`, `union`, `count`) and the common scalar and aggregate functions.
  - OCI MQL: `metric[interval]{dims}.grouping().statistic()` with dimension globs and alarm
    conditions.
  - OCI Logging search: `search "<scope>" | where … | sort by … | limit`.
  - IBM Cloud Logs: Lucene and DataPrime (`filter`, `orderby`, `limit`), streamed as
    server-sent events.
  - PromQL: selectors with all four matcher types and range vectors, `rate`, `irate`,
    `increase`, `delta`, `*_over_time`, the five aggregations with `by`/`without`, and vector
    and scalar arithmetic and comparison. Range functions do not extrapolate to the window
    edges, so results differ from Prometheus when samples do not line up with the window.
- **Shared gzip decoder.** Azure Monitor and IBM Logs clients send gzip bodies. The inflate
  implementation moved to `wire/gzip` so both cloud crates use one copy; no compression crate
  is on the approved dependency list. Prometheus remote write uses snappy, which the IBM
  Monitoring service decodes itself.
- **IBM ops are L1.** IBM publishes no Python SDK for Cloud Logs ingestion or the Prometheus
  endpoints, so tests use raw HTTP.

## [VERIFY]

- The IAM actions on the IBM excerpts (`logs.logs-data.write`, `logs.logs-data.read`,
  `sysdig-monitor.metrics.read`, `sysdig-monitor.metrics.write`) follow IBM's naming but are
  not checked against the IAM catalog.
