# Reference app: IBM Cloud

```
POST /orders ──> service ──> Object Storage
                    │ publishes
                    v
          Event Notifications topic ──webhook──> Code Engine function
                                                        │
                    Cloudant <──┐                       v
              PostgreSQL <──── worker <──────────────── Kafka
```

| File | What it is |
|---|---|
| `main.tf` | Every resource, a service ID each for the service and worker, and their policies. |
| `service.py` | The HTTP service. It writes the object and publishes its event. |
| `function/func.py` | The function, from the topic to the stream. |
| `worker.py` | The Kafka consumer: reads the object, writes Cloudant and PostgreSQL. |
| `cloud.py` | Clients, config, secrets, logs and metrics. |
| `check.py` | Sends one order and asserts the end state. |
| `provision.py` | `main.tf`'s resources made with the SDKs, where the provider cannot be downloaded. |
| `run_as.py`, `bootstrap.py` | The processes' API keys and the administrator's policy, for the local run. |

Run it with `../run.sh ibm`; see [the reference apps](../README.md). The database step needs
`MCLE_EXTERNAL_POSTGRES_URL`. `REFAPP_PROVISION=sdk ../run.sh ibm` skips Terraform; CI does
not allow it. The config is an object in its own bucket.

## Permissions

Each policy gives one role on one service. Object Storage and Secrets Manager grants name the
bucket or the secret, and the Event Notifications grant names the instance.

## Where MCLE differs from IBM Cloud

- **Logs and metrics are L1**, so `--strict=L2` rejects them. The runner runs the app under
  `--strict=L2` without them, then again with them under `--iam enforce` only.
- Object Storage events do not reach Code Engine (MCLE has no Code Engine subscriptions), so the
  service publishes the event to Event Notifications itself.
- Event Streams is not emulated as a Kafka service. The stream is MCLE's Kafka listener, with no
  authentication or policy checks.
- The Cloudant, Cloud Logs and Monitoring grants are not limited to an instance: MCLE cannot
  tell the instance from those requests.
- The narrower IBM roles (`Object Writer`, `SecretsReader`, `Sender`) grant nothing in MCLE, so
  the policies use `Reader` and `Writer`.
- Images pulled from the cloud registry are not part of this app.
