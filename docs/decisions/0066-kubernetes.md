# 0066: Kubernetes clusters and the Azure Functions host

- Status: accepted
- Date: 2026-12-24

## Context

[RFC 0009](../../rfcs/0009-container-runtime.md) item 7 runs one `rancher/k3s` container per
EKS, AKS, GKE, OKE and IKS cluster behind `--kubernetes`. It is tested against a stand-in CLI;
the real-engine tests (`tests/sdk/test_kubernetes_real.py`) run in the `sidecars` CI job and
have not been run yet.

## Departures from the RFC

- The API port is not published: a container on an internal network cannot publish one. MCLE
  listens on a free loopback port and carries each connection to the container. TLS runs end to
  end.
- The token webhook is not `/_mcle/k8s/tokenreview`. Each cluster has its own listener on the
  network gateway, with a random path, which answers only that container's address. No core
  change, and the cluster's pods cannot reach MCLE's gateway.
- A token is judged by replaying a read of its cluster through MCLE's gateway with the token's
  credential, so a principal who may not read the cluster is not authenticated. The RFC said
  any authenticated principal.
- `privileged` is not a field of `ContainerSpec`: the cluster engine passes `--privileged` to the
  CLI itself, so no facade can ask for it.
- An internal network has no default route and k3s will not start without one, so the container
  adds one through the network gateway, which forwards nothing.
- IKS needed a new service (`services/ibm/containers`) with an MCLE-authored spec excerpt. A
  cluster named by its name is judged by its id.
- k3s is started with `PodSecurity` `baseline` as the cluster default. It is a guard against
  accidents, not a boundary: a cluster administrator can label a namespace `privileged`.

## Image licence

As in [0059](0059-engine-image-licences.md) (research, not legal advice):
`rancher/k3s:v1.37.4-k3s1` is Apache-2.0 (LICENSE read on the release tag), about 93 MB
compressed for amd64. It carries other components (containerd, runc and others) under their own
licences, not audited layer by layer. The user's engine pulls it; MCLE ships and mirrors no
image. Verdict: use.

## To verify

- [VERIFY] The real-engine run: k3s boot on an internal network with the added default route,
  the webhook from the container to the gateway address, and each cloud's kubeconfig with the
  official Kubernetes client.
- [VERIFY] `aws eks get-token`, `oci ce cluster generate-token` and the GKE auth plugin from
  their own command lines. Tests build the same tokens with the SDKs.
- [VERIFY] The IBM CLI and Terraform provider against the kubeconfig zip.

## Azure Functions host (RFC 0009 item 8)

`java`, `dotnet`, `dotnet-isolated`, `powershell` and `custom` apps run in the Functions host
with `--sidecars`; `python` and `node` stay processes. Fn was done in 0064.

- The RFC expected a second invoke protocol. The host is instead a long-running HTTP workload of
  the compute engine, so MCLE forwards requests to it. `ContainerDef` gained `mounts` for
  directories MCLE makes itself.
- MCLE writes the host's secrets file with a master key and adds that key to forwarded requests.
  Paths under `/admin` and `/runtime` are refused.
- **Image terms.** As found for [0059](0059-engine-image-licences.md): the host's source is MIT,
  the images are built in a private repository, and the Microsoft registry's terms for them have
  **not been read** (this session could not open them). No image is used unless the user names
  it in `MCLE_RUNTIME_IMAGE_AZURE_<WORKER>`, and CI does not pull one.
  `tests/sdk/test_azure_functions_host_real.py` runs where the variable is set.
- [VERIFY] that the images honour `AzureWebJobsSecretStorageType=files` with the secrets mounted
  at `/azure-functions-host/Secrets`, listen where `ASPNETCORE_URLS` says, and start without
  `AzureWebJobsStorage`.
