# Reference app: Google Cloud

```
POST /orders ──> service ──> Cloud Storage ──notification──> Pub/Sub ──> Cloud Function
                    │                                                        │
                    │                    Firestore <──┐                      v
                    │            Cloud SQL (PostgreSQL) <── worker <── Kafka (Managed Kafka)
                    └── Parameter Manager, Secret Manager, Cloud Logging, Cloud Monitoring
```

| File | What it is |
|---|---|
| `main.tf` | Every resource, a service account each for the service, worker and function, and their bindings. |
| `service.py` | The HTTP service. It reads the config and the API token, and writes the object. |
| `function/main.py` | The function, from Pub/Sub to Kafka. |
| `worker.py` | The Kafka consumer: reads the object, writes Firestore and PostgreSQL. |
| `check.py` | Sends one order and asserts the end state. |
| `run_as.py` | Runs a process as its service account, for the local run. |
| `bootstrap.py` | Makes the Terraform identity the project's owner, for the local run. |

Run it with `../run.sh gcp`; see [the reference apps](../README.md). The PostgreSQL server must
listen on port 5432, because Cloud SQL has no port setting.

## Permissions

Bindings are on the bucket, topic and secrets where Google Cloud allows. Logging and monitoring
writers and `datastore.user` are project roles; the parameter accessor is limited to the one
parameter by a condition. The function's account has no role at all.

## What differs from a real deployment

- The function forwards the notification, not the object, and calls no Google API. MCLE gives
  only AWS functions an endpoint and an identity for their own calls.
- MCLE has no Managed Service for Apache Kafka: `kafka_bootstrap` is MCLE's Kafka listener, with
  no authentication or IAM. The worker creates the topic.
- A real gen2 function trigger also needs `roles/run.invoker` for its service account on the
  function's Cloud Run service. MCLE does not list functions as Run services, so
  `google_cloud_run_service_iam_member` is left out.
- Metrics are written with the Monitoring REST API: the Python client uses gRPC, which MCLE
  does not serve.
- Images pulled from the cloud registry are not part of this app.
