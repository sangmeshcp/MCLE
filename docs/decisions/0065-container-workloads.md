# 0065: Container workloads

- Status: accepted
- Date: 2026-12-24

## Context

[RFC 0009](../../rfcs/0009-container-runtime.md) PRs 5 and 6 add a compute engine and run
container services and jobs of the five clouds with it. No container engine was available while
they were written: they are tested against a stand-in CLI, and the tests with real images are in
the `sidecars` CI job.

## Departures from the RFC

- The `ComputeEngine` trait lives in `engines/compute`, not in `mcle-sdk`: only facades use it,
  and facades may depend on engines. `mcle-sdk` is unchanged. Its shapes differ from the
  sketch: `apply`, `status`, `run_job` and `delete`, with instance states, and an observer that
  receives log lines and stops.
- The network, gateway forwarding, pulls and cleanup of function containers moved to
  `mcle_runtime::ContainerHost`, which both use. A stop now waits, up to 3 seconds, for
  containers that are still starting.
- No ports are published. MCLE connects to the container's address on its internal network.
- Workload containers keep the engine's default capabilities except `NET_RAW`; images that
  bind port 80 or change user need them. Function containers still drop all.
- Removal is `rm -f`: there is no `SIGTERM` grace period.
- The ECS credentials endpoint is served per task on the network gateway, only to that task's
  address. AWS SDKs refuse a full URI that is not loopback or ECS's own address, so the same
  credentials are also set as variables. They last 7 days.
- `iam:PassRole` for roles a task definition holds is judged through an operation of MCLE's own,
  `McleCheckPassRole`; the Azure identity assignment likewise through `McleCheckAssignIdentity`.
  `xtask` now accepts a permission path that is a plain field name in a spec it cannot resolve.
- Scaling to zero and autoscaling are not modelled.
- Cloud Run, Azure, IBM and OCI workloads get no identity credentials.
- Azure Container Apps jobs are not built: the vendored specs do not describe them.
- The Azure Container Instances and OCI Container Instances specs, the Code Engine job run
  operations and the ingress operations of Cloud Run, Container Apps and Container Instances are
  MCLE-authored excerpts. Operation ids, paths and permission names need checking against the
  vendors' references. **[VERIFY]**

## Not verified

- Behaviour on Docker and Podman, including that the host reaches containers on an `--internal`
  network and that containers sharing a namespace work with `icc=false`.
- The ECS, Cloud Run, Container Apps, Code Engine and OCI response fields that SDKs do not
  require, against the real services. **[VERIFY]**
