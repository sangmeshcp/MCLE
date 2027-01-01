# Databases

Key-value and document databases are emulated in process. Relational databases and caches run as sidecar containers or point at a server you provide. So do OpenSearch domains, and Bigtable, Spanner and BigQuery queries, on emulators.

OpenSearch, MemoryDB, Azure MySQL, Bigtable, Spanner and BigQuery queries need MCLE 0.3.0 or
later.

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

See [0036](../decisions/0036-kvdoc.md).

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
The gRPC transport works too ([how to connect](../getting-started.md#grpc)), and listeners
(`on_snapshot`) work over gRPC only. GQL queries and Datastore property transforms are not
emulated.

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

## DynamoDB Accelerator

DAX subnet groups, parameter groups and clusters are control plane only. A cluster is
`available` once created and reports one node per replica, with discovery and node
endpoints on port 8111. Nothing listens on those endpoints: point the DAX client at the
DynamoDB endpoint instead. Only `query-ttl-millis` and `record-ttl-millis` can be set in a
parameter group.

`DescribeEvents` lists the changes made to clusters and groups, for 14 days.

## Amazon RDS records

- `DescribeEvents` lists what calls did to instances, clusters, snapshots and parameter groups,
  for 14 days (the last hour unless you ask for more). There are no events of MCLE's own, such
  as backups or maintenance.
- `DescribeOrderableDBInstanceOptions` answers from a fixed list of common instance classes for
  the engine versions `DescribeDBEngineVersions` lists. AWS offers many more.
- Snapshots and parameter groups can be copied within an account and region. Restoring a
  snapshot creates an instance or cluster with its settings and **no data**, so it is refused
  when the engine has a sidecar or external server.
- A read replica can be promoted unless it shares its source's running server.
- `DescribeDBParameters` shows the parameters you set, not the engine's defaults.
- RDS Proxy, custom cluster endpoints, DB shard groups and global clusters are records: nothing
  is pooled, forwarded or replicated, and their endpoint names accept no connections.
- Option groups accept a short list of well-known options per engine.
- Event subscriptions publish to their SNS topic for the events listed above.

DocumentDB and Neptune clients sign as `rds` and share its API, so MCLE's RDS operations answer
them, and the report lists their calls under `rds`.

## Databases and caches

RDS, ElastiCache, Azure Cache for Redis, Azure Database for PostgreSQL, Azure SQL, Memorystore
for Redis, Cloud SQL, OCI MySQL HeatWave, OCI Cache and IBM Cloud Databases keep their control plane in
MCLE. When a server is
created, MCLE can also give it a real endpoint that clients connect to. There are two ways
to provide one. Without either, the control plane works as before and endpoints point
nowhere.

- **External servers.** Set `MCLE_EXTERNAL_POSTGRES_URL`, `MCLE_EXTERNAL_MYSQL_URL`,
  `MCLE_EXTERNAL_SQLSERVER_URL`, `MCLE_EXTERNAL_REDIS_URL` or `MCLE_EXTERNAL_MEMCACHED_URL`
  to `scheme://user:password@host:port/database`. Every created server of that engine
  returns this endpoint. Databases and users are not created on external servers, and IBM
  Cloud Databases credentials name the database of your URL.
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
- **SQL Server licence.** Before it starts a SQL Server container, MCLE logs a warning:
  Microsoft's licence applies, and MCLE accepts it for you by setting `ACCEPT_EULA=Y`. The
  Developer edition it runs is for development and testing, not production. If you do not
  accept the licence, do not create SQL Server databases with
  `--sidecars` on; use
  `MCLE_EXTERNAL_SQLSERVER_URL` with a server of your own.
- Databases created through the API (Azure PostgreSQL and SQL databases, Cloud SQL databases)
  are created on the server. Cloud SQL users are created as superusers.
- Connect without TLS. Redis `sslPort` values are returned but serve plain TCP.
- RDS: standalone instances and Aurora clusters each get a server; instances in a cluster and
  read replicas share it, and there is no replication. Oracle and Db2 are control plane only.
  `DBName` (`DatabaseName` for clusters) is created on the server.
- IBM Db2: a Db2 instance is a `dashdb-for-transactions` resource instance. It is a record with
  no server, so resource keys for it are refused and the Db2 SaaS API (which the Terraform
  `ibm_db2` resource also calls) is not served.
- IBM Cloud Databases: PostgreSQL, MySQL, Redis and Elasticsearch (as
  [OpenSearch](#oci-search-with-opensearch)) instances get a server when the resource
  instance is created. The `admin` password is `parameters.admin_password`, else derived from the
  instance; reset it with the Cloud Databases API. Each resource key creates a login of its own
  and carries `connection` credentials. MongoDB, etcd and RabbitMQ are control plane
  only. The Cloud Databases v5 API (`/v5/ibm/...`) serves deployment info, users, connections,
  scaling groups, autoscaling, allowlists, configuration, backups and tasks; changes finish at once.
  The two v4 reads the Terraform provider's `ibm_database` makes are served too.

Sidecars need a container runtime and are never started in CI paths unless enabled.

## Azure SQL database policies

Short-term and long-term retention, geo-backup, security alert and transparent data encryption
policies exist from the moment a database does, belong to it and check what they are given
(retention 1 to 35 days, 7 for Basic; long-term periods up to ten years). The short-term
retention sets the database's `earliestRestoreDate`. No backups are taken, nothing is
encrypted and no alert is raised. Only data warehouse databases can be paused.

Firewall rules, auditing, elastic pools and failover groups have no SQL-specific behaviour:
they are stored as generic resources.

## Amazon OpenSearch Service

Domains are created, described, updated, tagged and deleted through the OpenSearch Service API
(`aws opensearch`, the SDKs). Without a server, a domain keeps its configuration and reports a
placeholder endpoint. With one, `Endpoint` is the domain's own endpoint on MCLE, and requests to
it are forwarded to a real OpenSearch.

```sh
mcle start --sidecars docker
aws --endpoint-url http://localhost:4700 opensearch create-domain --domain-name logs
# When Processing is false:
curl http://localhost:4700/_aws-es/us-east-1/logs/_cluster/health
```

- With `--sidecars`, each domain gets one container: `opensearchproject/opensearch:3.10.1` for
  `OpenSearch_3.x` and `2.19.9` for `OpenSearch_2.x` (Apache-2.0; pulled by your runtime, never
  shipped with MCLE). It runs as a single node with a 512 MB heap and needs about 1 GB of
  memory; single-node discovery needs no `vm.max_map_count` change. The security plugin is off:
  MCLE is what checks callers, and the container's port is published on loopback only.
- `MCLE_EXTERNAL_OPENSEARCH_URL=http://user:password@host:9200` uses a server of yours instead.
  It must speak plain HTTP, and serves the first domain that uses it until MCLE stops.
- The endpoint is reached by its host name (`search-<domain>-<id>.<region>.es.localhost:4700`,
  where your resolver knows `*.localhost`) or by the path `/_aws-es/<region>/<domain>/`, which
  needs no DNS (`url_prefix` in opensearch-py).
- Under `--iam enforce` a request needs `es:ESHttpGet`, `es:ESHttpPost` and so on, on
  `arn:aws:es:<region>:<account>:domain/<domain>/<path>`, from the caller's identity policies or
  the domain access policy; an explicit deny in either wins. Unsigned requests get only what the
  access policy grants to everyone. A path naming several indices (a list, a wildcard, `_all`)
  is denied if any of them could be. As in AWS, indices named only in a request body are not
  judged.
- **`Elasticsearch_x.y` domains run OpenSearch 2.19.9**, because of Elasticsearch's licence. MCLE
  logs a warning when it starts one. The server reports version 7.10.2, so clients made for
  Elasticsearch 7 up to 7.13 work; Elastic's own clients from 7.14 refuse to connect to
  OpenSearch, so use an OpenSearch client there. Features may differ from the version you chose.
- `OpenSearch_1.x` domains can be created but get no server: their endpoint answers `501`.
- Signatures are not verified, and fine-grained access control is not emulated.

See [0067](../decisions/0067-engine-databases.md).

The older Elasticsearch Service API (2015-01-01), which `aws es` and
`aws_elasticsearch_domain` use, is served over the same domains. A domain created without
`ElasticsearchVersion` is 7.10, not AWS's 1.5, and options that domains do not keep, such as
`AutoTuneOptions`, are refused.

## OCI Search with OpenSearch

Clusters are created, listed, updated and deleted through the OCI API and SDKs, with work
requests and the list of software versions. Without a server a cluster is `ACTIVE` at once with
placeholder private endpoints. With `--sidecars` (or `MCLE_EXTERNAL_OPENSEARCH_URL`) a cluster
is `CREATING` until its OpenSearch answers, and `opensearchPrivateIp` and `opensearchFqdn` name
it: on Linux a loopback address of its own on port 9200, `host:port` in `opensearchFqdn`
otherwise. As with a cluster's private endpoint in OCI, clients connect to it directly, over
plain HTTP and, here, without a password. Software 2.x runs 2.19.9 and 3.x runs 3.10.1. IAM
policies name `opensearch-clusters` or the `opensearch-family`.

Google Cloud and Azure have no managed OpenSearch of their own, and MCLE emulates none for
them. IBM Cloud Databases for Elasticsearch runs OpenSearch 2.19.9, with the same warning and limits
as an Amazon `Elasticsearch_x.y` domain. IBM offers versions 8.x, whose Elastic clients refuse to
connect: use an OpenSearch client. Connections are plain HTTP and any login is accepted. An
external server (`MCLE_EXTERNAL_OPENSEARCH_URL`) serves one deployment.

## OCI Cache

Clusters are created, listed, updated, moved between compartments and deleted through the OCI
API, SDKs and Terraform (`oci_redis_redis_cluster`), with their nodes and work requests. Without
a data plane a cluster is `ACTIVE` at once with placeholder endpoints. With `--sidecars` each
cluster is one Valkey node of its own, reached at `primaryFqdn`, `replicasFqdn` or
`discoveryFqdn` on port 6379, without TLS or a password (OCI Cache itself requires TLS, so turn
it off in the client). Node count, memory and shards are recorded and not applied; a sharded
cluster serves every hash slot from the one node. With `MCLE_EXTERNAL_REDIS_URL` every cluster
points at your server, and the port is part of the FQDN when it is not 6379. Backups, config
sets, OCI Cache users and cross-region replication are not implemented. IAM policies name
`redis-clusters` or the `redis-family`.

## Amazon MemoryDB

Clusters, subnet groups, parameter groups, ACLs, users and tags work with the AWS CLI, SDKs and
Terraform. Without a server a cluster is `available` at once with placeholder endpoints. With
`--sidecars` each cluster is one Valkey 7.2 node in cluster mode that serves every slot, so
cluster clients connect to `ClusterEndpoint` as they are used to, without TLS (turn TLS off in
the client even though `TLSEnabled` is reported). The users of the cluster's ACL are the
node's logins: passwords, access strings and changes to them apply to the running node, and
`open-access` lets anyone in. MCLE keeps password hashes only. An `iam` user connects with any
token. Every engine version runs Valkey 7.2.

With `MCLE_EXTERNAL_REDIS_URL` every cluster points at your server, whose logins MCLE leaves
alone; a cluster client needs that server to run in cluster mode.

## Azure Database for MySQL Flexible Server

Servers, databases, firewall rules, server parameters, name availability and start, stop and
restart work with the Azure SDKs, CLI and Terraform; writes are long-running operations. Without
a server backend a server is `Ready` at once with a `*.mysql.database.azure.com` name that
resolves to nothing. With `--sidecars` each server is a MySQL of its own (5.7, 8.0 or 8.4 by
`version`), `fullyQualifiedDomainName` names it on port 3306 (a loopback address of its own on
Linux), and databases are created and dropped on it. Stop stops the container and keeps its
data; delete and `/_mcle/reset` remove it. With `MCLE_EXTERNAL_MYSQL_URL` every server points at
your MySQL, which MCLE does not stop.

Firewall rules and parameters are recorded and not applied, and a new administrator password
does not reach a running server.

## Bigtable, Spanner and BigQuery

MCLE keeps instances, clusters, tables, datasets and databases itself, so administration works
without a container. Rows and queries need an emulator. Without one they answer
`UNIMPLEMENTED` with a message naming `--sidecars`. Clients talk to MCLE, which authorises and
records each call, applies faults and forwards it.

| Service | Client variable, set by `mcle env` | Sidecar image | External emulator |
|---|---|---|---|
| Bigtable | `BIGTABLE_EMULATOR_HOST` | `gcr.io/google.com/cloudsdktool/google-cloud-cli:596.0.2-emulators` | `MCLE_EXTERNAL_BIGTABLE_URL` |
| Spanner | `SPANNER_EMULATOR_HOST` | `gcr.io/cloud-spanner-emulator/emulator:1.5.63` | `MCLE_EXTERNAL_SPANNER_URL` |
| BigQuery | `BIGQUERY_EMULATOR_HOST` | `ghcr.io/goccy/bigquery-emulator:0.8.1` | `MCLE_EXTERNAL_BIGQUERY_URL` |

The external URL is `http://host:port` (Spanner's gRPC port, BigQuery's REST port).

**The Bigtable image is Google's Cloud CLI emulators image, and the terms of its contents are
Google's** ([Service Terms](https://cloud.google.com/terms/service-terms)). MCLE logs this
before it starts the container. If you do not accept them, set
`MCLE_EXTERNAL_BIGTABLE_URL` to a `cbtemulator` built from the Apache-2.0 source in
[google-cloud-go](https://github.com/googleapis/google-cloud-go).

BigQuery's client libraries need credentials. With the variables from `mcle env` they get a
token from MCLE, or pass `AnonymousCredentials` and `api_endpoint` as in the tests.

**Sandboxes.** Bigtable and Spanner sandboxes share an emulator, and each instance gets a
random name there, so they do not see each other's rows. BigQuery with `--sidecars` starts one
emulator per sandbox and project. An external BigQuery emulator serves one project (the one it
was started with) of one sandbox; other callers are refused.

**What is lost.** All three emulators keep rows in memory: they are gone when the emulator or
MCLE restarts, and on reset or delete. Spanner's recorded DDL is replayed on the next
connection. BigQuery's datasets and tables are created again from MCLE's records. Bigtable's
tables are created again, empty. After a reset of an external BigQuery emulator, datasets made
by SQL and stored query results stay on it until it restarts.

**IAM.** `--iam enforce` judges data calls on full names:
`projects/P/instances/I/tables/T`, a Spanner session under
`projects/P/instances/I/databases/D` (bindings on the database, instance or project apply), and
BigQuery tables. A BigQuery query needs `bigquery.jobs.create` and `bigquery.tables.getData`
on the project, because MCLE does not parse which tables it names. A statement other than a
single `SELECT` or `WITH`, or a job with a destination table, also needs
`tables.updateData`, `create` and `delete`.

**BigQuery without the emulator.** Datasets, tables and their IAM policies, and routines, need
no engine. Routines are stored but queries cannot call them. Row access policies are not
implemented: MCLE could not filter rows by them. A recorded job has finished, so cancelling it
changes nothing; deleting it removes MCLE's record.

**Bigtable administration.** Instances, clusters, tables, app profiles, backups, restore and
IAM policies need no engine. A data call naming an app profile the instance lacks fails, and one
that does not allow single-row transactions refuses them; routing and priority otherwise have no
effect. A backup holds the table's schema only (6 hours to 90 days), so creating, copying and
restoring backups is refused while the data emulator is in use. Authorized views, materialized
and logical views, schema bundles, table undelete and hot tablets are not implemented.

**Spanner backups.** `backups.create`, `copy` and `databases.restore` work without an emulator
and carry the database's schema, which is then all there is. While an emulator is configured,
creating a backup and restoring are refused, because the rows could not come along.

**What is not real.** No persistence, replication, autoscaling or performance behaviour, and no
backups of rows. The Spanner emulator runs one read-write transaction at a time (others are aborted
and retried), has no query plans, and MCLE does not send `RetryInfo` with `ABORTED`, so clients
back off on their own schedule. The BigQuery emulator is a community project with its own SQL
engine: check results that matter against BigQuery. MCLE implements query jobs only, not load,
copy or extract jobs or the Storage API. See [known gaps](../known-gaps.md) and decisions
[0059](../decisions/0059-engine-image-licences.md) and
[0063](../decisions/0063-google-data-engines.md).

## Azure AI Search

`Microsoft.Search/searchServices` is managed: services with their SKU, replica and partition
counts, name availability, admin keys (read and regenerated) and query keys. There is no search
data plane: no indexes or queries, and the keys open nothing.

## AlloyDB for PostgreSQL

Clusters, primary and read pool instances, users and operations. Creating a primary instance
starts the cluster's PostgreSQL server (a sidecar, or `MCLE_EXTERNAL_POSTGRES_URL`), and the
instance's `ipAddress` is where to connect. Read pools share that server. Without a database
server the instance is a record with an address nothing listens on. Secondary clusters,
backups, failover and the Auth Proxy are not implemented.

## DynamoDB streaming to Kinesis and 2017 global tables

A Kinesis streaming destination receives each change as part of the request that made it. The
2017.11.29 global tables (`CreateGlobalTable`) join empty tables with streams, alongside the
current version made with `ReplicaUpdates`. Contributor insights settings are kept only.
