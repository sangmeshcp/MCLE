# Functions

Function code runs as local processes: Python and Node.js handlers, and `provided.*`
runtimes with a `bootstrap` executable. No container engine is needed.

| Cloud | Deploy | Invoke |
|---|---|---|
| AWS Lambda | `ZipFile` or an S3 object; versions and aliases | `Invoke` (sync, async, dry run), [function URLs](networking.md#load-balancers-and-function-urls), [load balancer targets](networking.md#load-balancers-and-function-urls), SQS event source mappings, SNS, S3 notifications, EventBridge rules |
| Google Cloud Functions | Upload URL or a Cloud Storage object | The function's `run.app` and `cloudfunctions.net` URLs; Pub/Sub event triggers (CloudEvents) |
| Azure Functions | Kudu zip deploy or OneDeploy | HTTP triggers on `<app>.azurewebsites.net/api/<route>` |
| IBM Code Engine | Inline code or a zip | The function's `codeengine.appdomain.cloud` URL |
| OCI Functions | Image reference (not run), or a pre-built function with a `data:` URL as its source | `InvokeFunction` runs `data:` URL sources; for images it returns the request body |

A Lambda SQS event source mapping receives and deletes messages as the function's execution
role, so under `--iam enforce` the role needs `sqs:ReceiveMessage` and `sqs:DeleteMessage` on the
queue. When it does not, messages stay in the queue and the mapping's `LastProcessingResult`
says why.

To reach a function's own hostname, route it to MCLE (for example with `mcle tf`'s proxy or
the [DNS server](networking.md#dns)), or send the request to MCLE with the hostname in the
`Host` header.

## Settings

Lambda, Cloud Functions, Azure Functions and Code Engine functions run their code as local
processes. See [0030](../decisions/0030-functions-runtime.md).

| Environment variable | Default | Description |
|---|---|---|
| `MCLE_FUNCTIONS` | `auto` | `auto` or `process` runs function code; `mock` returns each payload unchanged. |
| `MCLE_PYTHON` | `python3` | Interpreter for Python runtimes. |
| `MCLE_NODE` | `node` | Interpreter for Node.js runtimes. |

Functions inherit only a minimal environment plus their own configuration. A function's own
SDK calls are sent back to the emulator, into the caller's sandbox.
