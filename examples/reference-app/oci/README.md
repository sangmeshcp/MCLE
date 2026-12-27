# Reference app: OCI

```
POST /orders ──> service ──> Object Storage ──Events──> Notifications topic ──> Function
                    │                                                              │
                    │                    NoSQL <──┐                                v
                    │         MySQL (HeatWave) <── worker <── Kafka (Streaming)
                    └── Vault, Logging, Monitoring
```

| File | What it is |
|---|---|
| `main.tf` | Every resource, a user and group each for the service and worker, and the policy. |
| `service.py` | The HTTP service. It reads the config and the API token, and writes the object. |
| `function/func.py` | The function, from the topic to the stream. |
| `worker.py` | The Kafka consumer: reads the object, writes NoSQL and MySQL. |
| `cloud.py` | Clients, config, secrets, logs and metrics. |
| `check.py` | Sends one order and asserts the end state. |
| `run_as.py` | Runs a process as its user, for the local run. |
| `bootstrap.py` | Gives the Terraform identity a policy of its own, for the local run. |

Run it with `../run.sh oci`; see [the reference apps](../README.md). The database step needs
`MCLE_EXTERNAL_MYSQL_URL`, as `mysql://user:password@host:port/database`. OCI has no parameter
store, so the config is an object in its own bucket.

## Permissions

The service may read the config bucket, create objects in the orders bucket and read its one
secret. The worker may read both buckets, use the one NoSQL table and read its one secret. Both
may write to the log group and publish metrics. The function calls no OCI API.

## What differs from a real deployment

- `function_image` is empty here, so the function's image is its source as a `data:` URL, which
  only MCLE runs. For OCI, build an image from `function/` with the Python FDK and set the variable.
- The service and worker sign as users. On OCI hosts, use instance or resource principals in
  dynamic groups.
- `run_as.py` signs with the administrator's key: MCLE reads who signs and does not check the
  signature, and `UploadApiKey` is not emulated.
- MCLE's Streaming Kafka endpoint is its own listener (`kafka_bootstrap`), with no
  authentication or policy checks.
- MCLE does not record the namespace of a posted metric for policies, so the metrics grant has
  no `target.metrics.namespace` condition.
- `check.py` empties the orders bucket, which OCI needs before it deletes one.
- The destroy takes about five minutes, which the OCI provider waits for the function application.
- Images pulled from the cloud registry are not part of this app.
