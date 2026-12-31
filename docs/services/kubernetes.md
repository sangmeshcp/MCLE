# Kubernetes

Not in 0.2.0: this is in [Unreleased](../../CHANGELOG.md#unreleased).

`mcle start --sidecars docker --kubernetes` (or `podman`; `MCLE_SIDECARS` and
`MCLE_KUBERNETES=1`) runs a real Kubernetes for every Amazon EKS, Azure AKS, Google GKE,
Oracle OKE and IBM Cloud Kubernetes Service cluster you create. It is one
`rancher/k3s:v1.37.4-k3s1` container per cluster, pulled by your container engine.

> **This runs privileged containers.** k3s needs `--privileged`. Whoever administers a cluster
> can take control of the machine MCLE runs on: they can lift the pod security default and run
> a privileged pod, which reaches the node container and from there the host. Treat access to a
> cluster's credentials as root on this machine, and do not use `--kubernetes` with IAM users or
> state you do not trust. Without the flag, MCLE starts nothing privileged and clusters are
> records, as before.

Tested in CI on rootful Docker on Linux. Podman, Docker Desktop and rootless engines are not
tried.

## What you get

A cluster is being created (`CREATING`, `Creating`, `PROVISIONING`, `deploying`) until its
`/readyz` answers, then ready. A start that fails gives the cloud's failed state with the reason.
The API server is reached at `https://127.0.0.1:<port>`, on the loopback address only.

| Cloud | Get credentials | Sign-in |
|---|---|---|
| EKS | `DescribeCluster`: `endpoint`, `certificateAuthority` | `aws eks get-token`, or any presigned `GetCallerIdentity` token |
| AKS | `az aks get-credentials` (list cluster user or admin credential) | Client certificate. Entra ID and `kubelogin` are not emulated |
| GKE | Cluster `endpoint` and `masterAuth.clusterCaCertificate` | Google access token |
| OKE | `CreateKubeconfig` | `oci ce cluster generate-token` |
| IBM | `applyRBACAndGetKubeconfig` | Client certificate with `admin`, else your IAM token |

```sh
mcle start --sidecars docker --kubernetes &
aws --endpoint-url http://localhost:4700 eks create-cluster --name dev \
  --role-arn arn:aws:iam::000000000000:role/eks --resources-vpc-config subnetIds=[]
aws --endpoint-url http://localhost:4700 eks wait cluster-active --name dev
aws --endpoint-url http://localhost:4700 eks update-kubeconfig --name dev
kubectl get nodes
```

For IBM, set the service URL of IBM's Go client (`IBM-Cloud/container-services-go-sdk`) to
`http://localhost:4700/global`. Its `VpcCreateCluster`, `VpcGetCluster`, `VpcGetClusters`,
`GetCluster`, `RemoveCluster` and `ApplyRBACAndGetKubeconfig` are tested, with and without
`--kubernetes`. It discards the body of a kubeconfig, so read that from the HTTP API. Its classic
`GetClusters` is not served.

An IBM cluster has worker pools, starting with `default`. Pools can be added, resized, labelled,
tainted, spread over zones and removed, but not the last one, and each worker is listed. A
zone's subnet must be in the pool's VPC. Workers are records: no VPC server is created for them,
and with `--kubernetes` the pools add no nodes.

### Red Hat OpenShift on IBM Cloud

A cluster with a `4.x_openshift` version is an OpenShift cluster. It needs at least two workers
and a Cloud Object Storage instance in `cosInstanceCRN`, as on IBM Cloud. **No OpenShift
runs:** the cluster is a record with and without `--kubernetes` (k3s is not used, so that
nothing passes for OpenShift), and asking for its kubeconfig returns 501.

`aws eks get-token` run by `kubectl` must reach MCLE too: keep `AWS_ENDPOINT_URL` (or
`mcle env`) set in that shell.

## Node pool names and labels

The cluster's one node carries the labels of all its node groups or pools, set and removed as
they change. The labels that name a pool hold the oldest or first one only:

| Cloud | Labels on the node |
|---|---|
| EKS | each node group's `labels`, `eks.amazonaws.com/nodegroup` |
| AKS | each agent pool's `nodeLabels`, `agentpool`, `kubernetes.azure.com/agentpool` |
| GKE | each node pool's `config.labels`, `cloud.google.com/gke-nodepool` |
| OKE | each node pool's `initialNodeLabels` (no label names the pool) |
| IBM | each worker pool's `labels`, `ibm-cloud.kubernetes.io/worker-pool-name` |

A key or value that is not valid Kubernetes syntax is left off the node. Taints are not applied.

## Who may do what

The credential and describe calls are judged by each cloud's IAM, so `--iam enforce` applies to
them. A bearer token is accepted when its holder may read that cluster (for IBM, may get its
kubeconfig), and then it is a cluster administrator (`system:masters`). Kubernetes RBAC is not
derived from cloud IAM, EKS access entries or `aws-auth`. MCLE verifies no token signatures, as
everywhere else.

Client certificates keep working until the cluster is deleted, whatever IAM says later.

## Network

Cluster containers join MCLE's internal network and have **no internet access**, so the API
works but pods cannot pull images (not even the pause image every pod needs, so pods stay
`Pending`). Set `MCLE_CONTAINER_EGRESS=1` to let containers reach the internet. Pods cannot
reach MCLE's endpoints.

## Limits and lifetime

- At most 8 clusters run at once, each limited to 4 GB of memory. A cluster that is not ready in
  five minutes has failed.
- Traefik, ServiceLB, metrics-server and the local-path provisioner are off.
- Deleting a cluster, resetting or stopping MCLE removes its container and volumes.
- State export keeps the clusters, not what is in them: after an import each starts again, empty,
  with new certificates and a new port.
