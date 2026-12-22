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
virtual-hosted buckets (`<bucket>.s3.localhost.localstack.cloud`) and Lambda function URLs
(`<id>.lambda-url.<region>.localhost.localstack.cloud`). The names resolve to `127.0.0.1`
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
- An access key does **not** select the account. LocalStack reads a 12-digit access key ID as
  the account ID; MCLE answers `000000000000` for any such key. To isolate tests, use
  [sandboxes](testing.md#sandboxes).
- The region comes from the request's signature, `us-east-1` by default.
- Queue URLs have the form `http://localhost:4566/000000000000/<queue>`, not
  `sqs.<region>.localhost.localstack.cloud`. `--public-host` changes the hostname.
- Generated IDs differ from LocalStack's. `--seed` makes them repeat between runs.

## Persistence

MCLE keeps state in memory and does not save it on its own. Export it and load it explicitly:

```sh
mcle state export --url http://localhost:4566 --file state.json
mcle start --compat localstack --state-import state.json
```

State changed after the last export is lost when the process stops. LocalStack state files and
Cloud Pods cannot be imported.

## What is missing

This table was checked against MCLE with boto3. [Known gaps](known-gaps.md) lists the
operations that are missing inside the services MCLE does have.

### Services that are answered by the wrong service

!!! warning
    Calls to these services are not modelled, and today **S3 answers them**. They usually fail
    with `404 NoSuchBucket`, some requests may succeed with S3's meaning, and the coverage
    report records them as S3 operations. `--strict` therefore **does not catch them**.

| Service | What you see |
|---|---|
| API Gateway (v1 and v2), EventBridge Scheduler and Pipes, OpenSearch (`es`, `opensearch`), Athena, AppSync, MSK (`kafka`), EFS, Bedrock, Amazon MQ | S3 `404` |
| Classic Elastic Load Balancing (`elb`) | Answered by Elastic Load Balancing v2 |

This list is not complete.

### Services that fail clearly

| Service | What you see |
|---|---|
| Step Functions, SES v2, Firehose, Cognito (user and identity pools), Glue, Resource Groups Tagging, Route 53 Resolver, SWF, Transcribe, Config, Batch, CodeBuild, X-Ray | `NotImplementedException`; `--strict` exits `10` |
| CloudFormation, SES v1, Redshift, Elastic Beanstalk | Not implemented, but the reply is JSON, so boto3 raises `ResponseParserError`; `--strict` exits `10` |

Without CloudFormation, deployments through CDK, SAM and the Serverless Framework do not
work. Terraform does ([Terraform](terraform.md)).

### Other differences

| Area | MCLE |
|---|---|
| Lambda runtimes | Python, Node.js and `provided.*`, run as local processes. No Java, .NET or Ruby, and no container images ([Functions](services/functions.md)). |
| ECS, EKS, EC2 | Control plane only. No containers, clusters or instances run. |
| RDS, ElastiCache | A database or cache server runs only with `--sidecars` ([Databases](services/databases.md)). |
| Email and SMS | None. |
| Web console | None. |
| Testcontainers module | None. |
| Persistence | Manual export and import only. |
| Windows | No native binary. |
