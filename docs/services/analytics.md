# Analytics

The control planes of AWS Glue, Amazon Athena and Amazon Redshift. Nothing here runs a query,
a crawl or a job: MCLE refuses those calls and does not make up results.

## AWS Glue

The Data Catalog keeps databases, tables with their versions, and partitions.
`GetPartitions` evaluates expressions that compare partition keys with literals, joined with
`AND`, `OR` and parentheses; other expressions are rejected. Crawlers, jobs and connections can
be created, read, updated and deleted, and all of them can be tagged. `StartCrawler` and
`StartJobRun` answer `NotImplementedException`.

## Amazon Athena

Workgroups (with the built-in `primary`), data catalogs, named queries, prepared statements and
tags. `GetDatabase`, `ListDatabases` and the table metadata calls read the Glue Data Catalog.
`StartQueryExecution` answers `NotImplementedException`, so resources that run SQL, such as
`aws_athena_database`, cannot be applied.

## Amazon Redshift

Clusters, including pause, resume and restore from a snapshot, subnet groups, parameter groups,
manual snapshots and tags. A cluster reports an endpoint, but no database listens there. IAM roles
cannot be attached yet. Redshift Serverless and the Redshift Data API are not served.
