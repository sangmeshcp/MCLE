# Reference apps

One small application per cloud, written with the cloud's own Python SDKs and provisioned by
Terraform with least-privilege IAM. An HTTP service reads config and a secret and stores an
order as an object; the object event reaches a queue or topic; a function forwards it to a
Kafka-compatible stream; a worker writes it to the key-value store and to a relational
database. Both send logs and a metric to the cloud's telemetry.

| Cloud | Object → queue or topic → function | Stream | Key-value | Relational |
|---|---|---|---|---|
| [AWS](aws/) | S3 → SQS → Lambda | MSK | DynamoDB | RDS PostgreSQL |
| [Azure](azure/) | Blob → Event Grid → Storage queue → Function | Event Hubs | Table storage | PostgreSQL |
| [GCP](gcp/) | Cloud Storage → Pub/Sub → Cloud Function | MCLE's Kafka | Firestore | Cloud SQL PostgreSQL |
| [OCI](oci/) | Object Storage → Notifications → Function | Streaming | NoSQL | MySQL HeatWave |
| [IBM](ibm/) | COS → Event Notifications → Code Engine | MCLE's Kafka | Cloudant | PostgreSQL |

Each directory stands alone; its README says what differs from the real cloud. Only
`run.sh` and `drive.sh` are shared.

## Running

```sh
pip install -r aws/requirements.txt
export MCLE_EXTERNAL_POSTGRES_URL=postgres://postgres:secret@localhost:5432/postgres
./run.sh aws            # or azure, gcp, oci, ibm
```

`run.sh` needs `mcle` (or `MCLE_BIN`), Terraform (or `TERRAFORM`), Python 3 with the cloud's
`requirements.txt`, and the database server. OCI uses
`MCLE_EXTERNAL_MYSQL_URL=mysql://user:password@host:3306/database` instead. Azure and GCP
expect PostgreSQL on port 5432.

The runner applies the Terraform with `mcle tf` and checks that a second plan is empty. It runs
the app under `mcle run --proxy`, so the SDKs keep the cloud's real host names, then asserts the
object, the key-value item, the database row, a log line and a metric, and destroys everything.
Every step runs with `--iam enforce --strict=L2`, so a missing permission or an emulation gap
fails the run. One exception: IBM's logs and metrics ([why](ibm/README.md)).

Without the database URL the database step is skipped, with a warning at the start and in the
result. With `CI` set it is an error instead.

## In other CI systems

GitHub Actions runs them on every change (`.github/workflows/ci.yml`). There are also files for
[CircleCI](../../.circleci/config.yml) and [Buildkite](../../.buildkite/pipeline.yml), both through
[ci/run.sh](ci/run.sh); **neither has been run on that system yet**.

They pass under `bazel test` too, which is not part of CI:

```sh
cd examples/reference-app
MCLE_BIN=$PWD/../../target/debug/mcle bazel test //:aws --test_env=PATH \
    --test_env=MCLE_EXTERNAL_POSTGRES_URL
```

## Common gaps

- What a function prints does not reach the cloud's log service.
- The Kafka protocol has no IAM checks.
- Only AWS Lambda functions are given MCLE's endpoint and credentials, so elsewhere the
  function only forwards the event to the stream and the worker does the rest.
- Container images pulled from the cloud's registry are not part of these apps.
