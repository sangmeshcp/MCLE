# Functions

Function code runs as local processes: Python and Node.js handlers, and `provided.*`
runtimes with a `bootstrap` executable. No container engine is needed for these. Container
images, and other Lambda runtimes, run in [containers](#containers) when you turn them on.

| Cloud | Deploy | Invoke |
|---|---|---|
| AWS Lambda | `ZipFile`, an S3 object or a container image; versions and aliases | `Invoke` (sync, async, dry run), [function URLs](networking.md#load-balancers-and-function-urls), [load balancer targets](networking.md#load-balancers-and-function-urls), SQS event source mappings, SNS, S3 notifications, EventBridge rules |
| Google Cloud Functions | Upload URL or a Cloud Storage object | The function's `run.app` and `cloudfunctions.net` URLs; Pub/Sub event triggers (CloudEvents) |
| Azure Functions | Kudu zip deploy or OneDeploy | HTTP triggers on `<app>.azurewebsites.net/api/<route>` |
| IBM Code Engine | Inline code or a zip | The function's `codeengine.appdomain.cloud` URL |
| OCI Functions | A container image, or a pre-built function with a `data:` URL as its source | `InvokeFunction` runs `data:` URL sources, and images with [containers](#containers) on |

A Lambda function's own SDK calls are made as its execution role, when the role exists, so
`--iam enforce` judges them against the role's policies. A function whose role was never
created keeps the caller's key.

A Lambda SQS event source mapping receives and deletes messages as the function's execution
role, so under `--iam enforce` the role needs `sqs:ReceiveMessage` and `sqs:DeleteMessage` on the
queue. When it does not, messages stay in the queue and the mapping's `LastProcessingResult`
says why.

To reach a function's own hostname, route it to MCLE (for example with `mcle tf`'s proxy or
the [DNS server](networking.md#dns)), or send the request to MCLE with the hostname in the
`Host` header.

Provisioned concurrency is recorded against versions and aliases and reported `READY`;
nothing is started early. Code signing configurations can be bound to functions: MCLE signs
nothing, so an enforcing one refuses deployments. A function's resource policy, set with
`AddPermission` or `PutResourcePolicy`, is judged by IAM. Durable executions are not
implemented.

## Containers

`mcle start --sidecars docker` (or `podman`, or `MCLE_SIDECARS`) lets functions run in
containers, beside the [database servers](databases.md). It is off by default, and without it
MCLE runs no container command. Function containers need MCLE 0.3.0 or later.

> **Rootful Docker or Podman on Linux.** The Docker CI job runs functions with real images.
> Podman has not been tried, and Docker Desktop and rootless engines are not expected to work.

- **Lambda image functions** (`PackageType: Image`) run your image, with its `ImageConfig`.
  The image needs a runtime interface client, as on AWS.
- **OCI image functions** run your image over the Fn contract (a Unix socket).
- **Names.** An ECR or OCIR image name is pulled from [MCLE's registry](registry.md), so push
  there first. Any other name is used as the engine knows it.
- **Without `--sidecars`**, invoking a Lambda image function fails with a `501` that names the
  flag. An OCI image that was pushed to MCLE's registry does the same; a reference that was
  never pushed still returns the request body, as before.
- Cloud Functions, Azure Functions and Code Engine functions deploy code, not images, and stay
  processes. A Code Engine code bundle in a registry is not run.

### Images and pulls

Image functions never receive your machine's registry credentials: MCLE pulls with a
configuration of its own. For a private image, pull it yourself first. `MCLE_IMAGE_PULL=never`
forbids pulls from outside (images in MCLE's own registry are still read from it).

### Zip runtimes without an interpreter

Java, .NET, Ruby and Go (`go1.x`) zip functions, and Python or Node.js when the host has no
interpreter, run in an image:

- By default, with `--sidecars`, in AWS's Lambda base images
  (`public.ecr.aws/lambda/<language>:<version>`). Their repository is Apache-2.0; the licences
  of everything inside them, and ECR Public's terms, have not been reviewed (decision
  [0059](../decisions/0059-engine-image-licences.md)). MCLE logs a warning the first time it uses
  one. `MCLE_RUNTIME_IMAGES=none` turns them off.
- `MCLE_RUNTIME_IMAGE_<RUNTIME>` names the image for one runtime, for example
  `MCLE_RUNTIME_IMAGE_JAVA21=public.ecr.aws/lambda/java:21`.

With `MCLE_FUNCTIONS=auto`, the default, runtimes the host can run stay processes.
`MCLE_FUNCTIONS=container` runs every Lambda zip function in an image.

### What a container may do

- All capabilities are dropped and new privileges forbidden. Memory is the function's size,
  with one CPU (two above 1,769 MB) and 1,024 processes.
- The only mounts are the function's code, read-only, or the socket directory of an Fn
  function. The engine's socket is never mounted.
- **No internet.** Containers join an internal network of MCLE's own and reach only MCLE.
  `MCLE_CONTAINER_EGRESS=1` allows the internet. MCLE listens on that network's gateway
  address, never beyond the machine. If it cannot, invocations fail and say why.
- Endpoint variables that name MCLE (`AWS_ENDPOINT_URL`) are rewritten to that address.
  Database sidecar addresses on `127.0.0.1` are not reachable from a function.
- Environment values are handed over in a private file, never on a command line. A value with
  a line break cannot be passed.
- Containers and the network carry the label `mcle.sidecar`. They are removed on delete,
  reset and stop, and at the next start after a crash. Nothing without the label is touched.

Running MCLE itself in a container with the engine's socket mounted gives it, and anyone who
can call it, the same power over the host that the socket gives.

### Azure Functions workers that need the host

With `--sidecars`, an app whose `FUNCTIONS_WORKER_RUNTIME` is `java`, `dotnet`,
`dotnet-isolated`, `powershell` or `custom` runs in the Azure Functions host, in a container from
an image **that you name**, for example:

```sh
export MCLE_RUNTIME_IMAGE_AZURE_POWERSHELL=mcr.microsoft.com/azure-functions/powershell:4-powershell7.4
```

The others are `MCLE_RUNTIME_IMAGE_AZURE_JAVA`, `..._DOTNET`, `..._DOTNET_ISOLATED` and
`..._CUSTOM`. Nothing is used by default: you accept the image's terms by naming it (decision
[0066](../decisions/0066-kubernetes.md)). The images are built for amd64.

The package you deploy is mounted read-only, and app settings become the host's environment.
HTTP requests are forwarded to the host; MCLE adds a master key of its own, so, as with Python
and Node.js apps, function keys are not asked of callers. The host's `/admin` and `/runtime`
APIs are not reachable. `WEBSITES_PORT` changes the port MCLE connects to (80). Deploying or
changing settings replaces the container on the next request.

Only HTTP triggers are served, invocations are not listed by the inspector, and there is no
storage account behind the host unless you set `AzureWebJobsStorage`. **This has not run with a
real host image yet**; the tests use a stand-in.

## Settings

Lambda, Cloud Functions, Azure Functions and Code Engine functions run their code as local
processes. See [0030](../decisions/0030-functions-runtime.md).

| Environment variable | Default | Description |
|---|---|---|
| `MCLE_FUNCTIONS` | `auto` | `auto` runs function code; `process` never uses containers; `container` runs Lambda zips in images; `mock` returns each payload unchanged. |
| `MCLE_SIDECARS` | off | Container CLI (`--sidecars`). |
| `MCLE_CONTAINER_EGRESS` | `0` | `1` lets function containers reach the internet. |
| `MCLE_IMAGE_PULL` | `missing` | `never` forbids pulls from outside. |
| `MCLE_RUNTIME_IMAGES` | `aws` | `none` stops the use of AWS's Lambda base images for zip runtimes. |
| `MCLE_RUNTIME_IMAGE_<RUNTIME>` | unset | Image for one runtime. |
| `MCLE_SIDECAR_TIMEOUT` | `60` | Seconds a function container has to start (databases default to 300). |
| `MCLE_PYTHON` | `python3` | Interpreter for Python runtimes. |
| `MCLE_NODE` | `node` | Interpreter for Node.js runtimes. |

Functions inherit only a minimal environment plus their own configuration. A function's own
SDK calls are sent back to the emulator, into the caller's sandbox.
