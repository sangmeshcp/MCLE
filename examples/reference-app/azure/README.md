# Reference app: Azure

```
POST /orders ──> service ──> Blob Storage ──Event Grid──> Storage queue ──> Azure Function
                    │                                        (dispatcher)        │
                    │                Table storage <──┐                          v
                    │              PostgreSQL flexible server <── worker <── Kafka (Event Hubs)
                    └── App Configuration, Key Vault, Application Insights
```

| File | What it is |
|---|---|
| `main.tf` | Every resource, a managed identity each for the service, worker and function, and their role assignments. |
| `service.py` | The HTTP service. It reads the config and the API token, and writes the blob. |
| `function/function_app.py` | The function, from the queue message to the stream. |
| `dispatcher.py` | Stands in for the function's queue trigger. |
| `worker.py` | The Kafka consumer: reads the blob, writes Table storage and PostgreSQL. |
| `telemetry.py` | Logs and metrics to Application Insights. |
| `check.py` | Sends one order and asserts the end state. |
| `run_as.py` | Runs a process with its managed identity, for the local run. |
| `bootstrap.py` | Gives the Terraform identity a deployer's roles, for the local run. |

Run it with `../run.sh azure`; see [the reference apps](../README.md). The PostgreSQL server must
listen on port 5432.

## Permissions

Each role assignment is on one container, queue, table, secret or store. The identity that runs
Terraform needs Owner, Key Vault Administrator and App Configuration Data Owner.

## What differs from a real deployment

- MCLE runs Azure Functions on HTTP triggers only, so `dispatcher.py` reads the queue, under the
  function's identity, and calls the function with its host key. On Azure, use a queue trigger
  and drop the dispatcher.
- MCLE's Event Hubs Kafka endpoint is its own listener (`kafka_bootstrap`), with no
  authentication or role checks. Real Event Hubs needs SASL settings on the Kafka clients.
- Telemetry is sent with the instrumentation key. MCLE cannot scope an Entra-authenticated
  ingestion to one Application Insights component.
- The function calls no Azure API. MCLE gives only AWS functions an identity.
- `check.py` reads blobs and entities with the account key.
- Images pulled from the cloud registry are not part of this app.
