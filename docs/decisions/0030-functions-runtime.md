# 0030 — The functions runtime

Date: 2026-12-06 · Status: accepted

Function services on every cloud run code through one host, `crates/mcle-runtime`. Facades map
their deployment and invocation shapes onto it.

## Decision

### The runtime

- **Process mode.** Each warm worker is a child process: `python3` or `node` running an
  embedded shim, or `./bootstrap` for `provided.*` runtimes. Workers speak the Lambda Runtime
  API to a local server on `127.0.0.1` with a free port, one per worker. No container engine is
  needed. `MCLE_PYTHON` and `MCLE_NODE` choose the interpreters.
- **Flavours.** The shims host four programming models:
  - Lambda handlers.
  - The Functions Framework (`http`, `cloud_event`), with the framework module stubbed.
  - Azure Functions, both the v1 `function.json` model and the v2 Python and v4 Node models.
  - OpenWhisk-style `main(params)` actions, used by IBM Code Engine.
- **Code.** Zip archives are extracted once per SHA-256 digest. The zip reader and DEFLATE
  decoder are part of the crate; Zip64 is not supported.
- **Pools.** Workers are kept warm per function and configuration digest. A code or
  configuration change, or a delete, stops the function's workers.
- **Limits.** A timeout stops the worker and reports `Task timed out after N seconds`.
  Output on stdout and stderr is captured as the invocation's log.
- **Modes.** `MCLE_FUNCTIONS` is `auto` (the default), `process` or `mock`. `mock` returns
  each payload unchanged. `auto` resolves to `process`.
- **Calls back into the emulator.** A function's environment points its own SDK at the
  emulator (`AWS_ENDPOINT_URL`) with the caller's sandbox access key, so its calls land in the
  same sandbox.

### Facades

- **AWS Lambda (L2).**
  - Code from `ZipFile` or S3, versions, aliases with weighted routing, and qualifiers.
  - `Invoke` with `RequestResponse`, `Event` and `DryRun`, `LogType: Tail`, function errors,
    payload limits and reserved concurrency.
  - Permissions, tags and account settings.
  - Event source mappings poll SQS queues, with batching and `ReportBatchItemFailures`.
  - SNS subscriptions, S3 notifications and EventBridge targets invoke functions.
- **Google Cloud Functions (L2).**
  - `generateUploadUrl` and the upload endpoint, deployment from an upload or a Cloud Storage
    object, updates and deletes.
  - HTTP functions are served at the function's `run.app` and `cloudfunctions.net` URLs.
  - Functions with a Pub/Sub `eventTrigger` receive CloudEvents when messages are published.
- **Azure Functions (L2).**
  - Function apps are `Microsoft.Web/sites` resources. App settings become the environment.
  - Kudu zip deploy and OneDeploy on `<app>.scm.azurewebsites.net`, with deployment status.
  - HTTP triggers on `<app>.azurewebsites.net/api/<route>`. A stopped app returns 403.
  - ARM lists the functions found in the deployed package, and serves host and function keys.
- **IBM Code Engine functions (L2).**
  - Functions with inline code or a zip, as a `data:` URL, in Node.js or Python runtimes.
  - Calls on `<name>.<project>.<region>.codeengine.appdomain.cloud` pass query, JSON body and
    `__ce_*` request fields as parameters. A result with `statusCode`, `headers` or `body` is
    the HTTP response; any other result is returned as JSON.
- **OCI Functions (L1).** `InvokeFunction` is served on the function's `invokeEndpoint`. OCI
  functions are container images, which the emulator does not run, so a synchronous call
  returns its request body. A detached call returns 202.

## [VERIFY]

- **AWS.** Event source mappings resume polling after a state import on the next Lambda
  request, not at startup.
- **Azure.** `WebApps_ListFunctionKeys` returns the swagger's `StringDictionary` shape, with
  keys under `properties`. Function and host keys are derived from the app id and are not
  checked on calls.
- **GCP.** The function URL hash and region code follow observed URLs, not a documented
  algorithm.
- **IBM.**
  - The runtime list is `nodejs-18`, `nodejs-20`, `nodejs-22`, `python-3.11` and
    `python-3.12`.
  - A function error returns 500 with `{"error": <message>}`.
- **OCI.** The echo behaviour stands in for image execution and is not what OCI returns.

## Not yet

- A container backend for image-based functions (Lambda container images, OCI Functions,
  Code Engine code bundles from a registry).
- Lambda layers, destinations and CloudWatch Logs delivery. (Function URLs arrived later; see [0041](0041-http-endpoints.md).)
- Cloud Functions triggers other than Pub/Sub, and first-generation functions.
- Azure Functions triggers other than HTTP, and the function key checks on calls.
- Code Engine function bindings to other services.
