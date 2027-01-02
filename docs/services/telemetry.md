# Logs, metrics and traces

Logs, metrics and traces are kept in one telemetry engine and queried with each cloud's own query language.

## Logs, metrics and alarms

Log events, metric data and alarm state live in the telemetry engine, shared by every cloud's
observability services.

- CloudWatch Logs: log streams, `PutLogEvents`, `GetLogEvents` (forward and backward tokens)
  and `FilterLogEvents`. Filter patterns support terms, quoted phrases, `?` alternatives, `-`
  exclusions, JSON expressions (`{ $.level = "ERROR" && $.ms > 100 }`) and space-delimited
  fields (`[ip, user, status=5*, bytes]`). Regular-expression patterns are rejected. Retention
  policies drop older events. Events more than 14 days old or 2 hours ahead are rejected, as in
  AWS.
- Metric filters turn matching events into CloudWatch metrics when the events are put,
  with `$field` values and dimensions and `defaultValue`.
- CloudWatch: `PutMetricData` (single values, value/count arrays and statistic sets),
  `GetMetricStatistics` (including percentiles), `GetMetricData` with metric math (`+ - * /`,
  parentheses, `SUM`, `AVG`, `MIN`, `MAX`, `METRICS()`), and `ListMetrics`. Metric data is kept
  for 15 days. Datapoints are aligned to the period.
- Metric alarms are evaluated when data is put for their metric, when they are created and when
  they are described. Static thresholds, `DatapointsToAlarm` and `TreatMissingData` are honoured.
  Anomaly-detection and metric-math alarms keep the state they are given. A transition records
  history and publishes the alarm's SNS actions in the AWS message format. `SetAlarmState` holds
  for one period before evaluation resumes.
- Composite alarms combine `ALARM`, `OK`, `INSUFFICIENT_DATA`, `AND`, `OR`, `NOT`, `TRUE` and
  `FALSE`; they are re-evaluated when a child changes state and run their own actions.
  `AT_LEAST` and actions suppressors are refused.

- Cloud Logging: `entries.write`, `entries.list`, listing and deleting logs, and log-based
  metrics (counters, `EXTRACT(...)` value extractors and label extractors) written to Cloud
  Monitoring as `logging.googleapis.com/user/<name>`. Filters use the Logging query language:
  comparisons on any field (`severity>=ERROR`, `resource.labels.zone="us-a"`,
  `jsonPayload.user:bob`, `labels.k:*`), `AND`, `OR`, `NOT`/`-`, parentheses and bare search
  terms. Regular expressions (`=~`, `!~`) are rejected.
- Cloud Monitoring: metric descriptors (created on first write for `custom.`, `external.` and
  `workload.googleapis.com` types), `timeSeries.create` and `timeSeries.list` with filters
  (`=`, `!=`, `starts_with`, `ends_with`, `has_substring`, `one_of`), per-series aligners (mean,
  sum, min, max, count, delta, rate, percentiles), cross-series reducers with `groupByFields`, and
  the `HEADERS` view. Alert policies are stored but not evaluated. Notification channels
  and dashboards (v1 API) are stored; channels are never verified or sent to.
- Cloud Trace: v2 `batchWrite` and `createSpan`, read back through v1 `traces.get` and
  `traces.list` (views, `root:`, `span:`, `latency:` and label filters, ordering), and v1
  `patchTraces`. Logging, Monitoring and Trace are served over gRPC too, so their GAPIC
  clients work ([how to connect](../getting-started.md#grpc)).
- Azure Monitor: the Logs Ingestion API (`Custom-X` and `Microsoft-X` streams fill table `X`)
  and Application Insights `/v2/track` and `/v2.1/track` (envelopes become rows of
  `AppRequests`, `AppDependencies`, `AppTraces`, `AppExceptions`, `AppEvents`, `AppMetrics`,
  `AppPageViews` and `AppAvailabilityResults`) write tables that every workspace shares. Log
  Analytics queries, batches and metadata read them in KQL: `where`, `project`,
  `project-away`, `project-rename`, `extend`, `take`, `top`, `sort`, `summarize` (with `bin()`
  and `count`, `sum`, `avg`, `min`, `max`, `dcount`, `percentile`, `make_list`, `make_set` and
  the `*if` forms), `count`, `distinct` and `union`. Gzip request bodies are accepted.
- OCI Monitoring: `PostMetricData`, `SummarizeMetricsData` and alarm conditions in MQL
  (`metric[1m]{dim = "a*"}.grouping().mean() > 80`, `absent()`), `ListMetrics`, alarm status
  and history. Alarms are evaluated when data is posted and notify their Notifications topics
  on each change between `OK` and `FIRING`.
- OCI Logging: `PutLogs` to a log created through the Logging API, and `SearchLogs` with
  `search "<compartment>[/<group>[/<log>]]" | where … | sort by … | limit n`.
- IBM Cloud Logs: `/logs/v1/singles` ingestion and `/v1/query` in Lucene or DataPrime
  (`source logs | filter … | orderby … | limit n`), returned as server-sent events.
- IBM Cloud Logs Routing: v3 targets (`ibm_logs_router_target`) are kept and checked. No logs
  are routed to them.
- IBM Cloud Monitoring: Prometheus remote write (snappy and protobuf) and `/prometheus/api/v1`
  `query`, `query_range`, `labels`, `label/<name>/values` and `series`. PromQL supports
  selectors with `=`, `!=`, `=~` and `!~`, range vectors, `rate`, `irate`, `increase`, `delta`,
  the `*_over_time` functions, `sum`, `avg`, `min`, `max` and `count` with `by` or `without`,
  and arithmetic and comparisons. Range functions do not extrapolate to the window edges.

## Azure Monitor alerts, action groups and autoscale

Metric alerts, action groups, activity log alerts and autoscale settings are validated Azure
Resource Manager resources.

- **Metric alerts** are evaluated when their scope is an Application Insights component: the
  standard metrics `requests/count`, `requests/failed`, `requests/duration`,
  `dependencies/count`, `dependencies/failed`, `dependencies/duration`, `exceptions/count` and
  `traces/count`, and custom metrics in the `Azure.ApplicationInsights` namespace with dimension
  filters. Evaluation runs every `evaluationFrequency` on the MCLE clock, over `windowSize`, so
  `POST /_mcle/clock/advance` triggers it. `metricAlerts/{name}/status` shows the result.
- **Other scopes** can be watched, but MCLE holds no metrics for them: their alerts never fire
  and report no status. Dynamic thresholds, web test criteria and several scopes in one alert
  are refused.
- **Action groups** notify email and SMS receivers through the mailbox (`/_mcle/mailbox`) and
  post to webhook, Logic App, Function and runbook URLs, in the common alert schema when the
  receiver asks for it. `createNotifications` sends a test and reports each receiver. Other
  receiver types are stored only.
- **Activity log alerts** never fire: MCLE keeps no activity log.
- **Autoscale settings** are stored; nothing is scaled.

With `--otlp-endpoint http://collector:4318`, everything ingested is also posted to `/v1/logs`,
`/v1/metrics` and `/v1/traces` in OTLP JSON. The log group or metric namespace is the
`service.name` and the account and region are `cloud.scope`. Export is best effort: a full
queue drops data and the first failure is logged.

## CloudWatch Logs Insights

`StartQuery` runs a Logs Insights QL query over the stored events at once, so `GetQueryResults`
already says `Complete`.

- Commands: `fields`, `display`, `filter`, `stats` (`count`, `count_distinct`, `sum`, `avg`,
  `min`, `max`, `pct`, `median`, `stddev`, `earliest`, `latest`, with `by` and `bin()`), `sort`,
  `limit`, `parse` (glob patterns or named groups) and `dedup`.
- JSON messages have their members as fields, nested ones with dotted names.
- Any other command, `SOURCE`, SQL and PPL are refused with `MalformedQueryException` or
  `InvalidParameterException`. Regular expressions have no lookaround or backreferences.

## AWS X-Ray

`PutTraceSegments` stores segment and subsegment documents as spans in the telemetry engine, so
with `--otlp-endpoint` they also reach a local Jaeger or Grafana. Summaries, `BatchGetTraces`,
the service graph and the trace graph are computed from the stored documents.

- `GetTraceSummaries` filter expressions: `ok`, `error`, `fault`, `throttle`, `partial`,
  `responsetime`, `duration`, `http.status`, `http.url`, `http.method`, `http.useragent`,
  `http.clientip`, `user`, `annotation.<key>` and `annotation[<key>]`, `service("name") { … }`
  and `edge("a", "b")`, joined with `AND`, `OR`, `NOT` and parentheses. Anything else is
  rejected with `InvalidRequestException`.
- Sampling rules (with the built-in `Default` rule), `GetSamplingTargets`, groups, tags and the
  encryption configuration are supported.
- No other service records segments by itself, and the daemon's UDP protocol is not served:
  send segments from the application, or run the X-Ray daemon with `--endpoint` pointing at MCLE.
