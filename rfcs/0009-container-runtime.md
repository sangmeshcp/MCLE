# RFC 0009: Real containers and Kubernetes (opt-in)

- Status: accepted 2026-12-24, with the recommended answers to the open questions; built after RFC 0016.
  PRs 1 to 6 are implemented, with the departures in decisions 0064 and 0065; not yet run on a real engine
- Author: Sangamesh patil
- Affects: `mcle-sdk` (`ContainerSpec`, `ExecutionBackend`, new compute engine trait,
  `HostConfig`), `mcle-runtime`, `engines/dbserver`, new `engines/compute`, `mcle-cli`, compute
  and Kubernetes facades. Principles 3, 8 and 9 (DESIGN §2). Plan item W2.8, decision D5.

## Motivation

The control planes for functions, containers and clusters exist, but little runs. Lambda runs
Python, Node and `provided.*` as host processes; container-image functions have no backend;
ECS, Cloud Run, Container Apps and Code Engine apps start nothing; no cluster has an API
server. `FunctionsMode::Container` exists, but `Functions::global` calls `resolve(false)`.
`ExecutionBackend` is declared in `mcle-sdk` and nothing implements it. `engines/dbserver`
already runs containers through a Docker-compatible CLI (`--sidecars`).

## Design

Nothing here is on by default. Without `--sidecars`, behaviour is exactly today's.

### One backend

The CLI lifecycle code in `engines/dbserver` (run, port, inspect, logs, `rm -f -v`, the labels
`mcle.sidecar` and `mcle.owner`, `reap_orphans`) moves to `mcle-runtime::container::CliBackend`.
`DbServers` then uses it. There is one place that starts, labels and reaps containers.

```rust
// mcle-sdk: extends the existing types
pub struct ContainerSpec {
    pub image: ImageRef,                 // { reference, auth: Option<RegistryAuth> }
    pub entrypoint: Vec<String>,
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
    pub ports: Vec<u16>,                 // published on 127.0.0.1, ephemeral host port
    pub mounts: Vec<Mount>,              // MCLE-owned paths only, read-only by default
    pub limits: Limits,                  // memory_mb, cpus, pids
    pub network: Network,                // Isolated | Egress | SharedWith(container id)
    pub privileged: bool,                // only the cluster path may set this
}
pub struct Container { pub id: String, pub ip: Option<IpAddr>, pub ports: BTreeMap<u16, u16> }
#[async_trait]
pub trait ExecutionBackend: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn available(&self) -> bool;
    async fn run(&self, spec: ContainerSpec) -> Result<Container, String>;
    async fn stop(&self, id: &str) -> Result<(), String>;
    async fn running(&self, id: &str) -> Result<bool, String>;
    async fn logs(&self, id: &str, tail: usize) -> Result<String, String>;
    async fn exec(&self, id: &str, argv: &[String]) -> Result<String, String>;
}
```

The core stays cloud-agnostic: it sees images, ports and environment. Choosing a base image,
rewriting a cloud registry name to MCLE's registry and building cloud environment variables
happen in facades.

### Functions

`mcle-runtime/src/process.rs` already serves the Lambda Runtime API per warm worker. Split the
worker from the way it is launched:

```rust
pub(crate) trait Launcher: Send + Sync {
    /// Starts user code that polls the Runtime API at `api`.
    async fn launch(&self, inv: &Invocation, api: SocketAddr) -> Result<Box<dyn Child>, FnError>;
}
```

`ProcessLauncher` is today's code; `ContainerLauncher` uses `ExecutionBackend`. Pooling,
timeouts, error documents and log capture stay single. `Invocation` gains `image:
Option<ImageRef>`.

- **Image functions:** run the image with `AWS_LAMBDA_RUNTIME_API` set.
- **Zip functions for Java, .NET, Ruby, Go:** the AWS base image for the runtime, code mounted
  read-only at `/var/task`. That the base image entrypoint uses an already set
  `AWS_LAMBDA_RUNTIME_API` instead of its own emulator is [VERIFY] before PR 3.
- With `--functions auto`, runtimes the host can run stay in process mode, so enabling database
  sidecars does not change working tests. `--functions container` forces containers.
- Azure Functions and Fn (OCI) use their own host protocols, not the Runtime API. They need a
  second invoke protocol and are [VERIFY]; they are the last function PR.

### Long-running workloads

A new `engines/compute` holds desired state and reconciles it, so facades only map shapes:

```rust
pub struct WorkloadSpec { pub containers: Vec<ContainerSpec>, pub replicas: u32,
                          pub ingress_port: Option<u16>, pub restart: Restart }
pub struct WorkloadStatus { pub desired: u32, pub running: u32, pub failure: Option<String>,
                            pub upstreams: Vec<SocketAddr> }
#[async_trait] pub trait ComputeEngine {
    async fn apply(&self, sb: &SandboxId, key: &str, spec: WorkloadSpec) -> Result<(), CloudError>;
    fn status(&self, sb: &SandboxId, key: &str) -> Option<WorkloadStatus>;
    async fn run_job(&self, sb: &SandboxId, key: &str, spec: WorkloadSpec) -> Result<String, CloudError>;
    async fn delete(&self, sb: &SandboxId, key: &str);
}
```

| Facade | Maps to |
|---|---|
| `aws/ecs` | tasks (`run_job`), services (`apply`) |
| `gcp/run`, `gcp/runv1` | services, jobs; both versions call the same engine |
| `azure/containerapps` | apps, jobs |
| `ibm/codeengine` | apps, jobs |
| Azure Container Instances, OCI Container Instances | new services, `run_job`/`apply` |

Containers of one task or group share a network namespace. A workload's cloud URL is served
through the gateway and proxied by its facade, so invoker IAM, faults and coverage apply.
Streaming and WebSocket ingress wait for the streaming body of RFC 0008.

### Kubernetes

One pinned `rancher/k3s` container per EKS, AKS, GKE, OKE or IKS cluster, API port published on
loopback, created as an LRO (`CREATING` until `/readyz` answers). `ComputeEngine` gains
`create_cluster`, `cluster_credentials` (CA and admin client certificate) and `delete_cluster`.

How each cloud's clients authenticate differs, and this is the main risk:

- **AKS:** the credential API returns a kubeconfig with the client certificate.
- **EKS, GKE:** client tools mint bearer tokens (`aws eks get-token`, the GKE auth plugin). k3s
  is started with a token webhook pointing at `/_mcle/k8s/tokenreview`, which resolves the
  principal through the cloud adapter and answers with groups.
- **OKE, IKS:** which of the two their CLIs expect is [VERIFY].

IAM governs the cloud API (create cluster, get credentials). In-cluster RBAC is Kubernetes'
own: authenticated principals get `system:masters` in the first version. Node pools stay L1.

### IAM, coverage, faults, sandboxes

All entry points are existing operations, so authorization, fault rules and coverage need no new
path. Function and task credentials are issued for the configured role or identity (DESIGN
§13.2), so downstream calls are evaluated. Container keys include the `SandboxId`; sandbox
expiry and reset stop its containers. When containers are off, an operation that would need
one (invoking an image function) returns a native error naming `--sidecars`; it never
pretends to run. Mock mode keeps its canned replies.

`--strict` judges by the declared level only (`coverage::violations`), so such a call to an L2
operation would pass. PR 3 makes the pipeline record L0 for a call that fails with
`ErrorKind::NotImplemented`, which is a one-line core change covered by this RFC.

### Security

- **The socket.** Access to the container daemon is effectively root on the host. MCLE only
  invokes the CLI the user names, never mounts the socket into a workload, and documents that
  running MCLE itself in a container with the socket mounted grants the same power.
- **Workload limits.** `--cap-drop=ALL` for functions [VERIFY base images work],
  `no-new-privileges`, memory/CPU/pid limits, no host mounts from user input. ECS or Kubernetes
  fields asking for `privileged`, host paths or host networking are rejected.
- **k3s needs `--privileged`.** It therefore needs a second opt-in, `--kubernetes`.
- **Reaching MCLE.** The gateway binds loopback, which Linux containers cannot reach. With
  sidecars, MCLE also listens on the gateway address of its own container network, never on
  `0.0.0.0`. `AWS_ENDPOINT_URL` and similar use a new `HostConfig::container_base_url`
  (facades set today's `public_base_url`, which is wrong inside a container). Each Runtime API
  listener accepts only its container's IP. Docker Desktop and Podman networking is [VERIFY].
- **No egress by default.** Workloads join an internal network; `MCLE_CONTAINER_EGRESS=1`
  allows the internet. Whether an internal network can still reach the host on every runtime
  is [VERIFY]; if not, say so and fail closed. Image pulls are the one egress, done by the
  daemon; `MCLE_IMAGE_PULL=never` forbids it for air-gapped CI.

## Sources and licences

No vendored specs beyond facade APIs already in use; new Container Instances facades need specs
from `azure-rest-api-specs` (MIT) and excerpts for OCI. No new Rust dependencies. Images are
pulled, not redistributed: k3s and the AWS base-image and runtime-emulator repositories carry
Apache-2.0 LICENSE files (checked); the licences of everything inside an image are [VERIFY].

## Cost against DESIGN §1.4

No containers, listeners or daemon probes without `--sidecars`, so start-up and idle RSS are
unchanged. Binary growth is small (no new crates from outside) [VERIFY, expect under 0.5 MB].
Container cold starts and k3s (hundreds of MB, tens of seconds) are outside the targets and
documented as such.

## Testing

- **No Docker:** a fake CLI script records its arguments, as the `dbserver` tests already do.
  Test specs, limits, network flags, reaping, sandbox separation and failure paths. A fake
  `ExecutionBackend` runs a Runtime API client to test `ContainerLauncher` end to end.
- **Docker CI job** (extend `sidecars`): SDK tests for an image function, a Java function, an
  ECS task calling S3 under `--iam enforce`, a Cloud Run request, and `kubectl get nodes` for
  EKS and AKS. Assert no labelled containers remain after exit.

## Alternatives

- **`bollard`** (in DESIGN §20): typed API, but a second way to drive containers, new weight,
  and no benefit for the operations needed. Revisit if CLI parsing proves fragile.
- **The runtime interface emulator inside base images:** no host listener, but custom images
  may lack it and it bypasses our Runtime API and its error shapes.
- **A fake Kubernetes API server:** not real Kubernetes; large and never complete.
- **kind or k3d:** an extra binary wrapping the same containers.

## Migration

Additive. `ExecutionBackend` has no implementers, so changing it breaks nothing in-tree.
`--sidecars` users see no change for Python, Node and `provided` functions.

## PR breakdown

1. `CliBackend` in `mcle-runtime`, `dbserver` moved onto it. *Accept:* existing sidecar tests.
2. `Launcher` split, no behaviour change. *Accept:* all Lambda SDK tests.
3. `ContainerLauncher`, host reachability, image functions, registry pull. *Accept:* push to
   MCLE's ECR, invoke, function writes to S3; no internet from inside.
4. Zip runtimes without host support. *Accept:* one test per runtime.
5. `engines/compute`, ECS. *Accept:* run, describe, stop; sandbox reset removes containers.
6. Cloud Run, Container Apps, Code Engine, Container Instances (one PR each).
7. k3s with AKS, then EKS/GKE with the token webhook, then OKE/IKS. *Accept:* `kubectl` works
   with the kubeconfig each cloud's own CLI produces.
8. Azure Functions and Fn hosts.

## Open questions

1. Should `--sidecars` alone enable function and workload containers? **Recommend** yes
   (one switch), with `--kubernetes` separate because it is privileged.
2. Default pull policy? **Recommend** `missing`, since the user opted in; document `never`.
3. Keep the CLI, or `bollard`? **Recommend** the CLI.
4. Which k3s version? **Recommend** one pinned version; report the requested version in the
   API and document the difference.
5. State export of running workloads? **Recommend** exporting desired state and recreating on
   import; container filesystems are not saved.
