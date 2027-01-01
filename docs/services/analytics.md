# Analytics

The control planes of AWS Glue, Amazon Athena and Amazon Redshift. Nothing here runs a query,
a crawl or a job: MCLE refuses those calls and does not make up results.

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
definitions that can be created, read, updated and deleted. Nothing runs: `StartCrawler`,
`StartJobRun` and `StartTrigger` answer `NotImplementedException`, and run lists are empty.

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
