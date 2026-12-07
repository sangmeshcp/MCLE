# Configuration

Each setting can be passed as a flag or an environment variable. A flag takes precedence over
its variable. `mcle start`, `mcle run` and `mcle tf` share the server settings below.

## Server settings

| Flag | Environment variable | Default | Description |
|---|---|---|---|
| `--bind` | `MCLE_BIND` | `127.0.0.1` | Address to listen on. The container image sets `0.0.0.0`. |
| `--port` | `MCLE_PORT` | `4700` (`start`); a free port (`run`, `tf`) | Port for HTTP and HTTPS. `0` picks a free port. |
| `--port-file` | `MCLE_PORT_FILE` | — | Once listening, write `{"http": <port>, "url": ..., "kafka": <port>, "amqp": <port>, "registry": <port>, "dns": <port>}` to this file. |
| `--public-host` | `MCLE_PUBLIC_HOST` | `localhost` | Hostname used in URLs MCLE generates, such as a Compose or CI service alias. |
| `--clouds` | `MCLE_CLOUDS` | all compiled in | Comma-separated clouds to enable: `aws,azure,gcp,oci,ibm`. |
| `--iam` | `MCLE_IAM` | `audit` | Access control mode: `off`, `audit` or `enforce` (see [IAM](#iam)). |
| `--seed` | `MCLE_SEED` | `0` | Seed for generated IDs. The same seed and the same calls give the same IDs. |
| `--clock` | `MCLE_CLOCK` | `real` | `real`, or `fixed:<RFC 3339 time>` to freeze time. |
| `--lro-delay-ms` | `MCLE_LRO_DELAY_MS` | `0` | How long long-running operations stay in progress, to exercise client polling. |
| `--state-import` | `MCLE_STATE_IMPORT` | — | Load a state snapshot at startup (see [State snapshots](testing.md#state-snapshots)). |
| `--faults` | `MCLE_FAULTS` | — | JSON file of fault rules to load at startup (see [Fault injection](testing.md#fault-injection)). |
| `--log-format` | `MCLE_LOG_FORMAT` | `text` | `text` or `json`. |
| `--no-tls` | `MCLE_NO_TLS` | off | Serve plain HTTP only. |
| `--ca-dir` | `MCLE_CA_DIR` | `$XDG_DATA_HOME/mcle/ca` or `~/.local/share/mcle/ca` | Where the local certificate authority is kept. |
| `--kafka-port` | `MCLE_KAFKA_PORT` | `9092` (`start`); a free port (`run`, `tf`, `--port 0`) | Port for the Kafka protocol. `0` picks a free port. |
| `--no-kafka` | `MCLE_NO_KAFKA` | off | Do not serve the Kafka protocol. |
| `--amqp-port` | `MCLE_AMQP_PORT` | `5672` (`start`); a free port (`run`, `tf`, `--port 0`) | Port for AMQP 1.0 (Event Hubs and Service Bus). `0` picks a free port. |
| `--no-amqp` | `MCLE_NO_AMQP` | off | Do not serve AMQP. |
| `--registry-port` | `MCLE_REGISTRY_PORT` | `5000` (`start`); a free port (`run`, `tf`, `--port 0`) | Port for the container registry (OCI distribution API). `0` picks a free port. |
| `--no-registry` | `MCLE_NO_REGISTRY` | off | Do not serve the container registry. |
| `--dns-port` | `MCLE_DNS_PORT` | `5353` (`start`); a free port (`run`, `tf`, `--port 0`) | UDP and TCP port for the DNS server. `0` picks a free port. |
| `--no-dns` | `MCLE_NO_DNS` | off | Do not serve DNS. |
| `--otlp-endpoint` | `MCLE_OTLP_ENDPOINT` | — | Export ingested logs, metrics and traces over OTLP/HTTP (JSON) to this `http://` collector (see [Logs, metrics and alarms](#logs-metrics-and-alarms)). |

`mcle run` and `mcle tf` add coverage settings ([Testing and CI](testing.md)). `mcle tf` also
adds Terraform settings ([Terraform](terraform.md)).

The client commands (`mcle env`, `wait`, `healthcheck`, `report`) find a running instance
through `--url` or `MCLE_ENDPOINT` (default `http://localhost:4700`).

## HTTPS

The same port serves HTTP and HTTPS. MCLE creates a local certificate authority on first start
and issues certificates for any hostname a client asks for, using TLS SNI. A client can then
connect to a real cloud hostname, such as `management.azure.com`, routed to the emulator.

The CA's private key never leaves `--ca-dir`. To trust the CA:

- `mcle env` and `mcle run` point the common trust variables at a bundle of the system roots
  plus the MCLE CA: `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`,
  `AWS_CA_BUNDLE` and `CURL_CA_BUNDLE`.
- `mcle ca export --out mcle-ca.pem` writes the CA certificate for anything else, such as a
  JVM trust store or the macOS keychain.
- `GET /_mcle/ca.pem` serves the same certificate from a running instance.

The Azure identity libraries require HTTPS. Use `--no-tls` only when no client needs it.

## IAM

Each cloud's own policy language is evaluated: AWS IAM policies, Azure RBAC role assignments,
Google Cloud IAM policies, OCI policy statements and IBM IAM access policies.

| Mode | Behavior |
|---|---|
| `off` | Requests are not evaluated. |
| `audit` (default) | Requests are evaluated and every decision is recorded, but nothing is denied. Use it to find out which permissions your code needs. |
| `enforce` | Requests that policy does not allow are denied with the cloud's native access-denied error. |

Every response carries the cloud's usual request ID header, such as `x-amzn-RequestId` or
`x-ms-request-id`. To see why a request was allowed or denied, look up its ID:

```sh
mcle iam explain --request-id <id>
# or
curl "http://localhost:4700/_mcle/iam/explain?request_id=<id>"
```

`mcle iam mode enforce` switches the mode of a running instance.

In `enforce` mode each cloud denies a request with its own error:

| Cloud | Status | Error |
|---|---|---|
| AWS | 403 | `AccessDenied` (query and XML protocols, S3) or `AccessDeniedException` (JSON protocols) |
| Azure | 403 | `AuthorizationFailed` |
| Google Cloud | 403 | `PERMISSION_DENIED`, with an `IAM_PERMISSION_DENIED` error detail |
| OCI | 404 | `NotAuthorizedOrNotFound` |
| IBM Cloud | 403 | `forbidden` (`AccessDenied` for Cloud Object Storage) |

On AWS, the resource policies of S3 buckets, SQS queues, SNS topics, KMS keys and Secrets
Manager secrets are evaluated with the caller's identity policies.

Guardrails and conditions are evaluated too:

| Cloud | Evaluated |
|---|---|
| AWS | Service control policies (AWS Organizations), permissions boundaries, session policies and session tags |
| Azure | Deny assignments (`DenyAssignmentAuthorizationFailed`), and ABAC conditions on role and deny assignments, including blob container and path conditions |
| Google Cloud | IAM conditions (a CEL subset) on version 3 policies, and IAM v2 deny policies on projects |
| OCI | Dynamic-group matching rules for instance and resource principals, and `where` clauses with request, target and tag variables |
| IBM Cloud | Context-based restrictions: rules allow a request only from an IP in one of their network zones |

The caller's IP, used by IBM context-based restrictions, is the first `X-Forwarded-For` hop,
or else the connection's address. Set the header to test a call from a particular network.

The decision records describe how each cloud is evaluated:

- AWS: [0010](decisions/0010-aws-iam-evaluation.md)
- Azure: [0011](decisions/0011-azure-rbac.md)
- Google Cloud: [0012](decisions/0012-gcp-iam.md)
- OCI: [0013](decisions/0013-oci-iam.md)
- IBM Cloud: [0014](decisions/0014-ibm-iam.md)
- Enforcement and resource policies: [0025](decisions/0025-iam-enforce.md)
- Guardrails and conditions: [0026](decisions/0026-iam-guardrails.md)

## Functions

Lambda, Cloud Functions, Azure Functions and Code Engine functions run their code as local
processes. See [0030](decisions/0030-functions-runtime.md).

| Environment variable | Default | Description |
|---|---|---|
| `MCLE_FUNCTIONS` | `auto` | `auto` or `process` runs function code; `mock` returns each payload unchanged. |
| `MCLE_PYTHON` | `python3` | Interpreter for Python runtimes. |
| `MCLE_NODE` | `node` | Interpreter for Node.js runtimes. |

Functions inherit only a minimal environment plus their own configuration. A function's own
SDK calls are sent back to the emulator, into the caller's sandbox.

## Kafka

`mcle start` serves the Kafka protocol on port 9092. With `--port 0`, and under `mcle run` and
`mcle tf`, it uses a free port, given as `ports.kafka` in `/_mcle/info` and as
`MCLE_KAFKA_BOOTSTRAP` in the command's environment. See
[0032](decisions/0032-kafka-wire.md).

Clients are given the address they connected to as the broker address. Set
`MCLE_PUBLIC_HOST` to give another host name instead. When MCLE listens on all interfaces, as
the container image does, the default is `localhost`.

TLS clients (`SSL`, `SASL_SSL`) use the same port and trust the local CA. SASL `PLAIN` and
`OAUTHBEARER` accept any credentials. A `PLAIN` user name that is a sandbox access key selects
that sandbox.

## Event Hubs and Service Bus over AMQP

`mcle start` serves AMQP 1.0 on port 5672, for the Event Hubs and Service Bus SDKs. Like Kafka, it uses a free
port with `--port 0` and under `mcle run` and `mcle tf`. The port is `ports.amqp` in
`/_mcle/info`. `mcle run` exports `MCLE_AMQP_ENDPOINT` and ready-made
`MCLE_EVENTHUB_CONNECTION_STRING` and `MCLE_SERVICEBUS_CONNECTION_STRING`, which are the same:

```
Endpoint=sb://localhost:5672;SharedAccessKeyName=RootManageSharedAccessKey;SharedAccessKey=mcle;UseDevelopmentEmulator=true
```

`UseDevelopmentEmulator=true` makes the SDKs use plain AMQP on the given port. Clients that
need TLS can use `amqps` on the same port, trusting the local CA. Any key is accepted; a key
name that is a sandbox access key selects that sandbox.

Event hubs and Kafka topics are the same logs, so events sent over AMQP can be read with a
Kafka client and the other way round. A hub created through Azure Resource Manager takes its
`partitionCount`; other hubs are created on first use with four partitions. See
[0033](decisions/0033-amqp-wire.md).

Service Bus queues, topics and subscriptions run on the queue engine. Peek-lock and
receive-and-delete, complete, abandon, dead-letter, lock renewal, peek, and scheduled messages
work. A queue or subscription created through Azure Resource Manager takes its `lockDuration`
and `maxDeliveryCount`; others are created on first use with a 60-second lock and ten
deliveries. A topic's messages go to its subscriptions, which are read at
`{topic}/Subscriptions/{name}`. Sessions, deferral and filter rules are not supported yet. See
[0034](decisions/0034-service-bus-amqp.md).

## DNS

`mcle start` serves DNS on port 5353 over UDP and TCP (a free port under `mcle run` and
`mcle tf`; `ports.dns` in `/_mcle/info`, `MCLE_DNS` from `mcle env`). It answers
authoritatively for every zone created through Route 53, Azure DNS and Private DNS, Cloud DNS,
OCI DNS and IBM DNS Services, public and private alike, and resolves `*.localhost` to
`127.0.0.1` and `::1`. Names outside those zones get `REFUSED`: the server does not recurse, so
point only the test domains at it.

```sh
dig @127.0.0.1 -p 5353 www.example.com
```

A, AAAA, CNAME (followed within the zones), NS, SOA, MX, TXT, SRV, PTR and CAA records are
served, with wildcard names, `NXDOMAIN` with the zone's SOA, and truncation over UDP. Route 53
alias records are served as CNAMEs to their target. Changes are visible as soon as the API call
returns. The server answers from the default sandbox. See
[0040](decisions/0040-dns-server.md).

## Load balancers and function URLs

Requests whose `Host` is an Application Load Balancer's `DNSName` or a Lambda function URL's
host are served as that endpoint, so the application's own paths never reach an AWS API:

```sh
curl -H "Host: web-abc123.us-east-1.elb.amazonaws.com" http://127.0.0.1:4700/api/items
curl -H "Host: <url-id>.lambda-url.us-east-1.on.aws" http://127.0.0.1:4700/
```

Listener rules (path, host, method, header and query conditions) choose between
`fixed-response`, `redirect` and `forward` actions. Forwarding to a `lambda` target group
invokes the function with the ALB event; function URLs use payload format 2.0. Other target
types answer 502, and `AWS_IAM` auth on function URLs is not enforced. See
[0041](decisions/0041-http-endpoints.md).

## Container registry

`mcle start` serves the OCI distribution API on port 5000, so `docker`, `podman`, `crane`,
`oras` and `helm` can push and pull images. Like Kafka, it uses a free port with `--port 0` and
under `mcle run` and `mcle tf`. The port is `ports.registry` in `/_mcle/info`, and `mcle run`
exports `MCLE_REGISTRY` as `host:port`. Docker treats `localhost` registries as insecure, so
no TLS setup is needed:

```
docker tag app localhost:5000/team/app:v1
docker push localhost:5000/team/app:v1
```

Clients follow the usual token flow: an unauthenticated request gets a `Bearer` challenge
naming `/token` on the registry port, and every request for a token succeeds. A user name or
password that is a sandbox access key selects that sandbox. That includes the token from ECR
`GetAuthorizationToken`, whose password is the caller's access key, so
`aws ecr get-login-password | docker login --username AWS --password-stdin localhost:5000`
logs in to the caller's sandbox. Repositories are created on first push.

ECR's image APIs read the same repositories. `repositoryUri` and `proxyEndpoint` point at the
local registry, and `GetDownloadUrlForLayer` returns a registry URL that needs no credentials.
The other clouds' registry APIs also read the same repositories:

| Cloud | Image path | API |
|---|---|---|
| Azure | `<repo>` | ACR's `/acr/v1` repository, tag and manifest API on the registry port, over HTTPS with the local CA (`azure-containerregistry`) |
| GCP | `<project>/<repository>/<image>` | Artifact Registry `dockerImages`, `packages`, `versions` and `tags`; `registryUri` points at the registry |
| OCI | `mcle/<repository display name>` | `ListContainerImages`, `GetContainerImage`, `DeleteContainerImage`, `RemoveContainerVersion` |
| IBM | `<namespace>/<repo>` | `list_images`, `list_image_digests`, `tag_image`, `inspect_image`, `get_image_manifest`, `delete_image`, `delete_image_tag` |

See [0035](decisions/0035-registry.md).

## DynamoDB

DynamoDB tables keep their items in the `kvdoc` engine. Item writes and reads work through the
SDKs, the CLI and Terraform:

- `PutItem`, `GetItem`, `UpdateItem` and `DeleteItem`, with condition, update and projection
  expressions, `ReturnValues` and `ReturnValuesOnConditionCheckFailure`.
- `Query` and `Scan` over the table and its global and local secondary indexes, with key
  conditions, filters, `Limit`, pagination, `Select` and parallel scan segments.
- `BatchGetItem`, `BatchWriteItem`, `TransactWriteItems` and `TransactGetItems`. A cancelled
  transaction reports `CancellationReasons` per item.
- `UpdateTable` adds and removes global secondary indexes, which are filled from the existing
  items, and turns streams on and off.
- Time to live: items whose TTL attribute is in the past are removed the next time the table
  is read.

Numbers are stored as decimals and compared numerically, and an item is limited to 400 KB.

With `StreamSpecification` set, every change is recorded. DynamoDB Streams (`ListStreams`,
`DescribeStream`, `GetShardIterator`, `GetRecords`) reads the records, with one shard per
stream. Records are kept for 24 hours. Removals by TTL carry the `dynamodb.amazonaws.com`
user identity.

See [0036](decisions/0036-kvdoc.md).

## Azure Table storage

Table storage is served on `<account>.table.core.windows.net` for storage accounts, and on
`<account>.table.cosmos.azure.com` for Cosmos DB accounts, so `azure-data-tables` works with
an account created through ARM or Terraform:

- Tables: create, delete, list and query by `TableName`.
- Entities: insert, get, replace, merge, upsert and delete, with ETags and `If-Match`. Typed
  properties (`Edm.Int64`, `Edm.DateTime`, `Edm.Guid`, `Edm.Binary`, `Edm.Double`) keep
  their types.
- Queries: OData `$filter` with `eq`, `ne`, `gt`, `ge`, `lt`, `le`, `and`, `or`, `not` and
  typed literals, `$select`, `$top`, and continuation tokens.
- Entity group transactions (`$batch`), applied atomically. All operations must share one
  partition key, and a failure reports the index of the operation that failed.

Entities are limited to 1 MB, 252 properties and 64 KB per property value.

## Azure Cosmos DB for NoSQL

The NoSQL API is served on `<account>.documents.azure.com` for Cosmos DB accounts created
through ARM or Terraform. Databases and containers are shared with the control plane, so a
container that `azurerm_cosmosdb_sql_container` creates is ready for `azure-cosmos`, and one
the SDK creates shows up in ARM. The account endpoint the SDK discovers is the one it called,
so point the client at that host through the emulator, over HTTP or HTTPS:

```python
CosmosClient("http://myacct.documents.azure.com:80/", credential=key,
             proxies={"http": "http://localhost:4700"})
```

- Databases and containers: create, read, list, query, replace (indexing policy and default
  TTL) and delete. Every container has one partition key range.
- Items: create, read, replace, upsert, delete and patch (`add`, `set`, `replace`, `remove`,
  `incr`, `move`, with a filter predicate), with ETags and `If-Match`.
- Queries: `SELECT` with `TOP`, `DISTINCT`, `VALUE`, `JOIN`, `WHERE`, `GROUP BY`,
  `ORDER BY` and `OFFSET … LIMIT`; parameters; aggregates (`COUNT`, `SUM`, `AVG`, `MIN`,
  `MAX`); and the common string, array, math and type-checking functions. Queries run over
  one partition or across partitions, and page with continuation tokens.
- Transactional batches of up to 100 operations in one partition, applied atomically.
- Time to live: the container's `defaultTtl` and each item's `ttl`.

Items are limited to 2 MB. Throughput, request units, change feed, stored procedures,
triggers and user-defined functions are not emulated.

## Firestore and Datastore

Firestore (native mode) is served on the emulator's root under `/v1/projects/…/databases/…/documents`,
and Datastore (Firestore in Datastore mode) under `/v1/projects/{project}:lookup` and the other
`projects` methods. Any database id, including `(default)`, works without creating it first.
Use the REST transport of the generated clients:

```python
from google.cloud.firestore_v1.services.firestore import FirestoreClient
FirestoreClient(transport="rest", credentials=AnonymousCredentials(),
                client_options=ClientOptions(api_endpoint="http://localhost:4700"))
```

- Firestore documents: get, list, create, patch with update masks and preconditions, delete,
  batch get, commit and batch write with field transforms (server time, increment, maximum,
  minimum, array union and removal), and collection id listing.
- Firestore queries: field, unary and composite (`AND`/`OR`) filters including `in`,
  `not-in` and `array-contains-any`; ordering with the implicit `__name__` order; cursors,
  offset, limit, projection and collection group queries; `count`, `sum` and `avg`
  aggregations.
- Datastore: lookup, commit (insert, update, upsert, delete, with `baseVersion` conflict
  detection), allocate and reserve ids, namespaces, structured queries with property,
  composite and ancestor filters, projections, `distinctOn`, cursors and aggregations.

Transactions are accepted and commits are atomic, but reads in a transaction do not lock.
The gRPC transport, listeners and real-time updates, GQL queries and Datastore property
transforms are not emulated.

## IBM Cloudant

Cloudant is served on `<account>.cloudantnosqldb.appdomain.cloud` (and `<account>.cloudant.com`).
Each account name is its own set of databases. Point the SDK at the emulator and send the
account host:

```python
client = CloudantV1(authenticator=IAMAuthenticator("any-api-key", url="http://localhost:4700"))
client.set_service_url("http://localhost:4700")
client.set_default_headers({"Host": "myacct.cloudantnosqldb.appdomain.cloud"})
```

- Databases: create, read, list, `_dbs_info` and delete.
- Documents: create, read, update and delete with revisions and `If-Match`, `_all_docs`,
  `_bulk_docs`, `_bulk_get` and `_changes` (with `doc_ids` and selector filters).
- Queries: `_find` with Mango selectors (all combination and condition operators; `$regex`
  takes common regular expressions), `fields`, `sort`, `limit`, `skip` and bookmarks, and
  JSON indexes through `_index`. As in Cloudant, a sort needs an index on its fields.

Gzip-compressed request bodies, which the Cloudant SDKs send, are accepted for every IBM
service. Design documents with views, search indexes, attachments, partitioned queries and
replication are not emulated.

## OCI NoSQL Database

Tables are created from DDL and their work requests finish at once:

```python
nosql = oci.nosql.NosqlClient(config, service_endpoint="http://localhost:4700")
nosql.create_table(oci.nosql.models.CreateTableDetails(
    name="users", compartment_id=comp,
    ddl_statement="CREATE TABLE users (id INTEGER, region STRING, PRIMARY KEY(SHARD(region), id))",
    table_limits=oci.nosql.models.TableLimits(max_read_units=10, max_write_units=10,
                                              max_storage_in_g_bs=1)))
```

- Tables: `CREATE TABLE` (types, `NOT NULL`, `DEFAULT`, shard and primary keys, `USING TTL`),
  `ALTER TABLE` add and drop columns, limits, compartments. Tables are addressed by OCID or
  by name with a compartment.
- Indexes: create, get, list and delete. They are recorded but do not change query plans.
- Rows: put with `IF_ABSENT`, `IF_PRESENT` and `If-Match` versions, get and delete, with TTL.
- Queries: `SELECT` with `WHERE`, paths into JSON columns, `GROUP BY`, aggregates,
  `ORDER BY`, `DISTINCT`, `LIMIT` and `OFFSET`; `INSERT`, `UPSERT`, `UPDATE ... SET` and
  `DELETE`; `DECLARE`d variables; prepared statements and paging.

Joins, `NESTED TABLES`, child tables, identity columns and on-demand capacity are not
emulated.

## Databases and caches

RDS, ElastiCache, Azure Cache for Redis, Azure Database for PostgreSQL, Azure SQL, Memorystore
for Redis, Cloud SQL, OCI MySQL HeatWave and IBM Cloud Databases keep their control plane in
MCLE. When a server is
created, MCLE can also give it a real endpoint that clients connect to. There are two ways
to provide one. Without either, the control plane works as before and endpoints point
nowhere.

- **External servers.** Set `MCLE_EXTERNAL_POSTGRES_URL`, `MCLE_EXTERNAL_MYSQL_URL`,
  `MCLE_EXTERNAL_SQLSERVER_URL`, `MCLE_EXTERNAL_REDIS_URL` or `MCLE_EXTERNAL_MEMCACHED_URL`
  to `scheme://user:password@host:port/database`. Every created server of that engine
  returns this endpoint. Databases and users are not created on external servers.
- **Sidecars.** `mcle start --sidecars docker` (or `MCLE_SIDECARS=docker`; `podman` works
  too) starts one container per created server and removes it when the server is deleted
  or MCLE stops. Containers left by a MCLE process that died are removed at the next start.
  The engine version follows the requested one where an image exists. Override an image
  with `MCLE_SIDECAR_IMAGE_<ENGINE>` and the start timeout with `MCLE_SIDECAR_TIMEOUT`
  (seconds, default 300). `--sidecars off` disables them.

```sh
mcle start --sidecars docker
```

- Servers whose API has a port field are published on `127.0.0.1` at a free port. Azure
  PostgreSQL, Azure SQL and Cloud SQL have no port field, so on Linux each server gets its
  own loopback address (`127.0.0.2`, `127.0.0.3`, ...) on the standard port, returned as its
  host name. On other systems they share `127.0.0.1`, which supports one server per engine.
- The administrator login and password given at creation are the server's superuser. For
  SQL Server, MCLE creates that login with `sysadmin`; the `sa` password is generated.
- Databases created through the API (Azure PostgreSQL and SQL databases, Cloud SQL databases)
  are created on the server. Cloud SQL users are created as superusers.
- Connect without TLS. Redis `sslPort` values are returned but serve plain TCP.
- RDS: standalone instances and Aurora clusters each get a server; instances in a cluster and
  read replicas share it, and there is no replication. Oracle and Db2 are control plane only.
  `DBName` (`DatabaseName` for clusters) is created on the server.
- IBM Cloud Databases: PostgreSQL, MySQL and Redis instances get a server when the resource
  instance is created. The `admin` password is `parameters.admin_password`, else derived from the
  instance; reset it with the Cloud Databases API. Each resource key creates a login of its own
  and carries `connection` credentials. MongoDB, Elasticsearch, etcd and RabbitMQ are control plane
  only. The Cloud Databases v5 API (`/v5/ibm/...`) serves deployment info, users, connections,
  scaling groups, autoscaling, allowlists, configuration, backups and tasks; changes finish at once.

Sidecars need a container runtime and are never started in CI paths unless enabled.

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
  the `HEADERS` view. Alert policies are stored but not evaluated.
- Cloud Trace: v2 `batchWrite` and `createSpan`, read back through v1 `traces.get` and
  `traces.list` (views, `root:`, `span:`, `latency:` and label filters, ordering), and v1
  `patchTraces`. The Logging and Monitoring GAPIC clients for Python, Go and Java use gRPC,
  which MCLE does not serve; use their HTTP/JSON clients or the discovery-based clients.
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
- IBM Cloud Monitoring: Prometheus remote write (snappy and protobuf) and `/prometheus/api/v1`
  `query`, `query_range`, `labels`, `label/<name>/values` and `series`. PromQL supports
  selectors with `=`, `!=`, `=~` and `!~`, range vectors, `rate`, `irate`, `increase`, `delta`,
  the `*_over_time` functions, `sum`, `avg`, `min`, `max` and `count` with `by` or `without`,
  and arithmetic and comparisons. Range functions do not extrapolate to the window edges.

With `--otlp-endpoint http://collector:4318`, everything ingested is also posted to `/v1/logs`,
`/v1/metrics` and `/v1/traces` in OTLP JSON. The log group or metric namespace is the
`service.name` and the account and region are `cloud.scope`. Export is best effort: a full
queue drops data and the first failure is logged.

## Determinism

Use `--seed` and `--clock fixed:...` together for reproducible tests. Generated IDs, ARNs,
OCIDs, ETags and timestamps then repeat exactly from run to run:

```sh
mcle start --seed 42 --clock fixed:2030-01-01T00:00:00Z
```

## Management API

A running instance has a management API under `/_mcle`. Except for `ready`, `health`,
`ca.pem` and `env`, the requests act on the sandbox named in the `x-mcle-sandbox` header, or
on the default sandbox ([Sandboxes](testing.md#sandboxes)).

| Method and path | Purpose |
|---|---|
| `GET /_mcle/health` | Liveness. |
| `GET /_mcle/ready` | `200` once the emulator accepts requests, `503` before. |
| `GET /_mcle/info` | Enabled clouds, services with their fidelity levels, and settings. |
| `GET /_mcle/env?format=sh\|json&cloud=<cloud>` | The variables `mcle env` prints. |
| `GET /_mcle/ca.pem` | The local CA certificate. |
| `POST /_mcle/reset` | Delete all resources (in the sandbox, or everywhere). |
| `GET /_mcle/state/export`, `POST /_mcle/state/import` | Export or import a state snapshot. |
| `POST /_mcle/sandboxes`, `GET /_mcle/sandboxes`, `DELETE /_mcle/sandboxes/<id>` | Manage sandboxes. |
| `GET`, `POST`, `PUT`, `DELETE /_mcle/faults` | Read, add, replace or clear fault rules. |
| `GET /_mcle/report?format=md\|json\|junit` | Coverage report. |
| `GET /_mcle/lro`, `GET /_mcle/lro/<id>` | Long-running operations. |
| `GET /_mcle/iam/explain?request_id=<id>` | The IAM decision for a request. |

The management API is stable in shape but may gain fields before 1.0. Breaking changes are
listed in the [changelog](../CHANGELOG.md).
