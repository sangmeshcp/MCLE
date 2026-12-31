# Migrating from LocalStack

This guide moves a test suite or a development setup from LocalStack to MCLE. Read
[What is missing](#what-is-missing) first: if your code needs one of those services, MCLE
cannot replace LocalStack for it yet.

LocalStack behaviour changes between its releases and editions. Where this page mentions it,
check it against the version you use.

## Endpoint

MCLE listens on port `4700`. With `--compat localstack` it behaves like this:

```sh
mcle start --compat localstack
```

- `start` listens on `4566`, unless `--port` or `MCLE_PORT` says otherwise. `mcle run` and
  `mcle tf` still pick a free port and export its address.
- `GET /_localstack/health` lists the installed AWS services as `available`, with
  `"edition": "community"` and MCLE's own version number. Scripts that wait for this endpoint
  keep working. A script that compares the version with a LocalStack version does not.

The flag is off by default. `MCLE_COMPAT=localstack` sets it too.

Hostnames under `localhost.localstack.cloud` work with or without the flag, including
virtual-hosted buckets (`<bucket>.s3.localhost.localstack.cloud`), Lambda function URLs
(`<id>.lambda-url.<region>.localhost.localstack.cloud`) and API Gateway invoke URLs
(`<id>.execute-api.localhost.localstack.cloud`). The names resolve to `127.0.0.1`
through public DNS, so they need a network that can resolve them.

In a container, publish the port and point the health check at it:

```sh
docker run --rm -p 4566:4566 -e MCLE_ENDPOINT=http://localhost:4566 \
  ghcr.io/sangmeshcp/mcle:<version> start --compat localstack
```

`<version>` must be a release that has `--compat`.

## Environment variables and tools

SDKs and the AWS CLI honour `AWS_ENDPOINT_URL`, so most projects need no code change:

```sh
eval "$(mcle env --cloud aws --url http://localhost:4566)"
```

`awslocal` reaches MCLE on port `4566` without changes (checked for `s3` and `sqs`). Other
LocalStack tools have not been tried.

LocalStack's own settings have no effect on MCLE. These are the closest equivalents:

| LocalStack | MCLE |
|---|---|
| `GATEWAY_LISTEN`, `EDGE_PORT` | `--bind`, `--port` |
| `LOCALSTACK_HOST` | `--public-host` |
| `SERVICES` | `--clouds` selects whole clouds; every service of a cloud is always on |
| `DEBUG`, `LS_LOG` | `MCLE_LOG=debug`, `--log-format json` |
| `PERSISTENCE` | See [Persistence](#persistence) |
| `ENFORCE_IAM` | `--iam enforce` |

All flags are listed in [Configuration](configuration.md).

## Init hooks

LocalStack runs scripts from `/etc/localstack/init/ready.d`. MCLE runs the files of one
directory, in sorted order, once it is listening:

```sh
mcle start --compat localstack --init-dir ./init
```

| File | What happens |
|---|---|
| `*.sh` | Run with `sh`, with the variables `mcle env` prints. |
| `*.seed.yaml`, `*.seed.yml`, `*.seed.json` | Resources are created from the file. |
| `*.state.json`, `state.json` | A state snapshot is imported. |

Other files, including `*.py`, are ignored. There are no `boot`, `start` or `shutdown`
stages. A failing script stops MCLE. A script that calls `awslocal` needs it installed and
MCLE on port `4566`; `aws` alone works on any port.

A seed file creates AWS buckets (with objects), secrets, parameters, queues and topics, and
can send any other HTTP request. Write lists in block style (`- name`), not inline
(`[name]`):

```yaml
aws:
  buckets:
    - uploads
  queues:
    - jobs
```

## Accounts, regions and IDs

- The account is `000000000000`, as in LocalStack's default.
- An access key ID of exactly 12 digits selects that account, as in LocalStack. To isolate
  tests, prefer [sandboxes](testing.md#sandboxes). S3 presigned POST forms are an exception:
  they always use the default account.
- The region comes from the request's signature, `us-east-1` by default.
- Queue URLs have the form `http://localhost:4566/000000000000/<queue>`, not
  `sqs.<region>.localhost.localstack.cloud`. `--public-host` changes the hostname.
- Generated IDs differ from LocalStack's. `--seed` makes them repeat between runs.

## Persistence

MCLE keeps state in memory unless you name a directory, the counterpart of `PERSISTENCE=1`:

```sh
mcle start --compat localstack --state-dir ./mcle-state
```

State is loaded at start, saved at shutdown, and saved every 5 seconds while it changes
(`--state-interval-ms`). Unlike LocalStack's init hooks, `--init-dir` and `--seed-file` are
skipped when state was restored, unless you pass `--init-on-restore`.
[Persistence](configuration.md#persistence) lists what is not saved.

Named snapshots, the counterpart of local Cloud Pods, work on any running instance:

```sh
mcle state save baseline --url http://localhost:4566
mcle state load baseline --url http://localhost:4566
```

LocalStack state files and Cloud Pods cannot be imported.

## What is missing

This table was checked against MCLE with boto3. [Known gaps](known-gaps.md) lists the
operations that are missing inside the services MCLE does have.

### Services

Calls to a service MCLE does not have fail as not implemented (boto3 raises a `ClientError`
with code `NotImplementedException`), and `--strict` exits `10`. Among them:

- **Compute and integration:** SWF, Batch, AppSync, Elastic Beanstalk, classic Elastic Load
  Balancing.
- **Data:** Amazon MQ, EFS.
- **Everything else:** Transcribe, Config, CodeBuild, Route 53 Resolver.

0.2.0 also lacks EventBridge Scheduler and Pipes, Firehose, MSK, OpenSearch, Cognito, Bedrock
and Resource Groups Tagging, which are in [Unreleased](../CHANGELOG.md#unreleased).

This list is not complete. Versions up to 0.1.0 answer some of these calls from S3 instead,
usually with `404 NoSuchBucket`.

CloudFormation deploys JSON and YAML templates of the [listed resource types](services/cloudformation.md)
and fails on anything else, so check a CDK, SAM or Serverless Framework app against that list.

### Other differences

| Area | MCLE |
|---|---|
| Lambda runtimes | Python, Node.js and `provided.*` run as local processes. Other runtimes and container images need `--sidecars`, which is not in 0.2.0 ([Functions](services/functions.md#containers)). |
| ECS, EKS, EC2 | EC2 instances never run. ECS tasks run only with `--sidecars` and EKS clusters only with `--kubernetes`, neither in 0.2.0 ([Containers](services/containers.md), [Kubernetes](services/kubernetes.md)). |
| RDS, ElastiCache | A database or cache server runs only with `--sidecars` ([Databases](services/databases.md)). |
| API Gateway | HTTP, REST and WebSocket APIs, on their own hostnames. No VTL templates or `_user_request_` paths ([Networking](services/networking.md)). |
| Athena, Glue, Redshift | Definitions only: no query, crawl or job runs, and no database listens at a Redshift endpoint ([Analytics](services/analytics.md)). |
| X-Ray, IAM Identity Center, App Runner | X-Ray stores and summarizes segments ([Logs, metrics and traces](services/telemetry.md)). Identity Center has no sign-in portal ([User sign-up and sign-in](services/user-identity.md)). App Runner runs no containers ([Containers](services/containers.md)). |
| Email and SMS | SES (v1 and v2) and SNS SMS are captured, never sent, and read from `/_mcle/mailbox`, not LocalStack's `/_aws/ses`. No SMTP ([Email and SMS](services/mail.md)). |
| Web console | None. |
| Testcontainers module | No drop-in for LocalStack's. MCLE has its own [test libraries](test-libraries.md), some of which start it in a container. |
| Persistence | `--state-dir` and local named snapshots; no remote Cloud Pods. |
| Windows | No native binary. |
