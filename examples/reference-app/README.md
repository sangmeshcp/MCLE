# Reference apps

One small application per cloud, written with the cloud's own Python SDKs and provisioned by
Terraform with least-privilege IAM. An HTTP service stores an order as an object; the object
event reaches a queue or topic; a function forwards it to a Kafka-compatible stream; a worker
writes it to the key-value store and to PostgreSQL. Both processes read config and a secret and
send logs and a metric to the cloud's telemetry.

```sh
export MCLE_EXTERNAL_POSTGRES_URL=postgres://postgres:secret@localhost:5432/postgres
./run.sh aws            # or azure, gcp, oci, ibm
```

`run.sh` needs `mcle` (or `MCLE_BIN`), Terraform (or `TERRAFORM`), Python 3 with the cloud's
`requirements.txt`, and a PostgreSQL server. It applies the Terraform with `mcle tf`, checks
that a second plan is empty, runs the app under `mcle run`, asserts the object, the key-value
item, the database row, a log line and a metric, and destroys everything. Every step runs with
`--iam enforce --strict=L2`, so a missing permission or an emulation gap fails the run.

Without `MCLE_EXTERNAL_POSTGRES_URL` the database step is skipped, with a warning at the start
and in the result. With `CI` set it is an error instead.
