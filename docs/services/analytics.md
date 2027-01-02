# Analytics

AWS Glue, Amazon EMR, Amazon Athena and Amazon Redshift. Nothing here runs a crawl, and code and
queries run only in containers you ask for with `--sidecars`: otherwise MCLE refuses or keeps them
waiting and does not make up results.

## Athena queries on Trino

Off unless you ask: set `MCLE_ATHENA_QUERIES=trino` and start with `--sidecars`. The first query
then pulls the Trino image (over 1 GB; `MCLE_TRINO_IMAGE` replaces it) and starts one Trino for
the caller, which reads the Glue Data Catalog and S3 through MCLE with a copy of the caller's
credentials. `StartQueryExecution`, `GetQueryExecution`, `GetQueryResults`,
`ListQueryExecutions`, `BatchGetQueryExecution` and `StopQueryExecution` work, and results are
written as CSV to the output location.

Trino only approximates Athena: Athena's Hive DDL (`CREATE EXTERNAL TABLE`), `UNLOAD`, query
parameters and result reuse are refused or fail, and error messages differ. Define tables with the
Glue API. No real Trino image has been run in MCLE's tests; `MCLE_TEST_TRINO=1` selects the test
that does.

## Amazon EMR

Clusters, steps, instance groups and fleets, security configurations, scaling and
auto-termination policies, block public access and tags. A cluster is a record: no machines are
made, and capacity is reported as requested. Without `--sidecars` steps stay `PENDING` and say
that nothing runs them.

With `--sidecars`, a `command-runner.jar` step whose arguments start with `spark-submit` runs in
a container of `spark:3.5.10-python3` (`MCLE_SPARK_IMAGE` replaces it), one container a step,
with Spark in local mode. The step's output goes to `{LogUri}{cluster}/steps/{step}/stderr`,
its state follows the container's exit code, and `ActionOnFailure` is applied. The container
gets temporary credentials of the step's execution role, or of the role named like the
cluster's instance profile, and `AWS_ENDPOINT_URL`.

How `s3://` paths reach MCLE:

- The application and what `--jars`, `--py-files` and `--files` name are read from MCLE's S3
  by MCLE, as that role, and mounted into the container read-only. This needs nothing of the
  image.
- Paths the application itself reads or writes go through Hadoop's S3A connector, which MCLE
  points at itself (`fs.s3a.endpoint`, path style; `s3://` and `s3n://` are mapped to it). The
  plain Spark image does not ship that connector (`hadoop-aws`), and MCLE downloads nothing, so
  such a step fails and says so. Name an image that has it with `MCLE_SPARK_IMAGE`.
- The plain image has no `boto3` either.

No real Spark image has been run in MCLE's tests; they use a stand-in container CLI.

## AWS Glue

The Data Catalog keeps databases, tables with their versions, partitions, partition indexes,
user-defined functions and column statistics. `GetPartitions` evaluates expressions that compare
partition keys with literals, joined with `AND`, `OR` and parentheses; other expressions are
rejected. Indexes and statistics are recorded; statistics are never computed.

The schema registry holds AVRO and JSON schemas. A new AVRO version is checked against earlier
ones by the schema's compatibility mode and is recorded with status `FAILURE` if it does not
pass. Compatibility is not checked for JSON, which needs `NONE` or `DISABLED`, and PROTOBUF is
refused.

Crawlers, jobs, connections, classifiers, security configurations, triggers and workflows are
definitions that can be created, read, updated and deleted. `StartCrawler` and `StartTrigger`
answer `NotImplementedException`.

### Job runs

Without `--sidecars`, `StartJobRun` answers `NotImplementedException`. With it, a `glueetl` job
runs with `spark-submit` and a `pythonshell` job with `python3`, each in a container of the plain
Apache Spark image (`MCLE_SPARK_IMAGE`). MCLE reads the script, `--extra-py-files`,
`--extra-jars` and `--extra-files` from its S3 as the job's role and mounts them, and what the
script writes goes to CloudWatch Logs (`/aws-glue/jobs/output` or
`/aws-glue/python-jobs/output`, stream named by the run). `GetJobRun`, `GetJobRuns`,
`BatchStopJobRun`, retries, timeouts and concurrency limits work.

AWS Glue's own Python library (`awsglue`) is **not** available.
A script that imports it ends `FAILED` and says so. Only plain Spark and Python run. As for
EMR steps, `s3://` paths inside a script need an image with `hadoop-aws`, and the plain image has
no `boto3`.

## Amazon Athena

Workgroups (with the built-in `primary`), data catalogs, named queries, prepared statements and
tags. Configurations and catalog parameters are checked and recorded. `GetDatabase`, `ListDatabases` and the table metadata calls read the Glue Data Catalog.
`StartQueryExecution` answers `NotImplementedException`, so resources that run SQL, such as
`aws_athena_database`, cannot be applied.

## Amazon Redshift

Clusters, including pause, resume and restore from a snapshot, subnet groups, parameter groups,
manual snapshots, Classic security groups, snapshot copy grants, IAM role attachment and tags. A
cluster reports an endpoint, but no database listens there, so `GetClusterCredentials` returns a
password that nothing accepts. Snapshot copy and audit logging settings are recorded: nothing is
copied or delivered. Redshift Serverless and the Redshift Data API are not served.

## Amazon Managed Service for Apache Flink

`kinesisanalyticsv2` keeps applications with their versions, operations, snapshots, tags,
logging options and VPC settings, and the inputs, outputs and reference data of SQL
applications. Without `--sidecars` they are records and `StartApplication` is refused.

With `--sidecars`, a `FLINK-1_20` or `FLINK-2_2` application whose code is a jar in S3 runs as one
JobManager in application mode and one TaskManager of the Apache Flink image (`MCLE_FLINK_IMAGE`
replaces it). MCLE reads the jar as the service execution role, puts the property groups at
`/etc/flink/application_properties.json`, where AWS's runtime library reads them, and sends the
containers' output to the application's CloudWatch logging option. AWS's connectors are not in the
image. Snapshots are records: no savepoint is taken or restored. SQL and Studio notebook
applications do not run. No real Flink image has been run in MCLE's tests.

## Amazon Managed Workflows for Apache Airflow (MWAA)

`mwaa` keeps environments and their tags. Without `--sidecars` they are records: they report
`AVAILABLE`, nothing runs behind them, and web tokens, CLI tokens and `InvokeRestApi` are refused.

With `--sidecars` each environment is one container of the Apache Airflow image
(`MCLE_AIRFLOW_IMAGE`) running `airflow standalone`. The DAGs under `DagS3Path` are read from
MCLE's S3 as the execution role, and copied again every 30 seconds.
`AirflowConfigurationOptions` become `AIRFLOW__SECTION__KEY` variables, and DAGs that use boto3
reach MCLE. `InvokeRestApi` calls Airflow's REST API, and `WebserverUrl` is the web server's
loopback address, with authentication turned off. Plugins, requirements, startup scripts and
Airflow 2 are refused. No real Airflow image has been run in MCLE's tests.

SDKs put `api.`, `env.` or `ops.` before the endpoint's host name for MWAA. With a local
endpoint, turn that off (boto3: `Config(inject_host_prefix=False)`) or use a host name whose
prefixed form resolves to MCLE.
