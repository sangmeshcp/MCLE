# Reference app: AWS

```
POST /orders ──> service ──> S3 ──event──> SQS ──> Lambda ──> MSK (Kafka) ──> worker ──> DynamoDB
                    │                                                           │   └──> RDS PostgreSQL
                    └── SSM parameter, secret, CloudWatch Logs and metrics ─────┘
```

| File | What it is |
|---|---|
| `main.tf` | Every resource, and one IAM role each for the service, the worker and the function. |
| `service.py` | The HTTP service. It reads the config and the API token, and writes the object. |
| `function/handler.py` | The Lambda function, from queue to stream. |
| `worker.py` | The Kafka consumer, to DynamoDB and PostgreSQL. |
| `check.py` | Sends one order and asserts the end state. |
| `run_as.py` | Runs a process under its IAM role, for the local run. |

Run it with `../run.sh aws`; see [the reference apps](../README.md).

## Permissions

No statement uses a wildcard action. The only `Resource = "*"` is `cloudwatch:PutMetricData`,
which has no resource type in IAM; the `cloudwatch:namespace` condition limits it to the app's
namespace.

## What differs from a real deployment

- The function's package holds only `handler.py`. MCLE runs it with the host's Python, which has
  `boto3` and `kafka-python`. For AWS, install `kafka-python` into `function/` before the apply,
  and give the function a `vpc_config` (with `ec2:*NetworkInterface*` permissions) to reach MSK.
- The service and worker roles trust the account, so the runner can assume them. Use your
  compute service's principal instead.
- MCLE does not check IAM on the Kafka protocol, so the roles carry no `kafka-cluster:*`
  statements and `--iam enforce` says nothing about who may produce or consume. MSK with IAM
  authentication would need them.
- MCLE does not copy function output to CloudWatch Logs, so the function's log lines are not
  checked. The service's and worker's are.
- Images pulled from the cloud registry are not part of this app: everything runs as processes.
