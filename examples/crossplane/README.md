# Crossplane

**Untested against a cluster.** These manifests have not been applied to Kubernetes, and no
Crossplane provider has been run against MCLE. The fields were checked against the CRD schemas in
the providers' sources. The endpoint settings, for the same queue and bucket, were run with the
Terraform `aws` provider (which the Crossplane provider is built on, at another version) against
`mcle start` with the Service's host name. Treat the example as a starting point.

Only the AWS provider's `ProviderConfig` can name an endpoint, so only AWS has manifests.

| Cloud | Provider source and version read | Endpoint override in `ProviderConfig` |
|---|---|---|
| AWS | [provider-upjet-aws v2.11.0](https://github.com/crossplane-contrib/provider-upjet-aws/tree/v2.11.0) | `spec.endpoint` |
| Azure | [provider-upjet-azure v3.0.0](https://github.com/crossplane-contrib/provider-upjet-azure/tree/v3.0.0) | None. `environment` names an Azure cloud, `msiEndpoint` only the sign-in endpoint. |
| Google Cloud | [provider-upjet-gcp v3.2.0](https://github.com/crossplane-contrib/provider-upjet-gcp/tree/v3.2.0) | None. `universeDomain` changes the domain of every host name, not the endpoint URL. |
| Oracle Cloud | [crossplane-provider-oci v2.2.1](https://github.com/oracle/crossplane-provider-oci/tree/v2.2.1) | None. `ProviderConfig` holds only credentials. |
| IBM Cloud | [provider-ibm-cloud v0.6.0](https://github.com/crossplane-contrib/provider-ibm-cloud/tree/v0.6.0) (last commit 2022) | None. `ProviderConfig` holds credentials and a region. |

Do not point the other four at MCLE with test credentials and expect them to stay local: they call
the real clouds. MCLE's HTTPS proxy (`mcle run --proxy`, `mcle tf`) listens on the loopback
address only, so a provider pod cannot use it. Endpoint variables set on a provider pod were not
tried.

## AWS

With Crossplane 2 installed in a test cluster:

```sh
kubectl apply -f aws/mcle.yaml
kubectl apply -f aws/provider.yaml
kubectl wait provider.pkg --all --for=condition=Healthy --timeout=5m
kubectl apply -f aws/providerconfig.yaml -f aws/resources.yaml
kubectl wait queue.sqs.aws.m.upbound.io/orders -n mcle-system --for=condition=Ready --timeout=5m
```

To see the queue in the emulator, keep this running:

```sh
kubectl port-forward -n mcle-system svc/mcle 4700
```

and in another terminal:

```sh
curl -s http://localhost:4700/_mcle/report
```

To add a resource of another service, install its provider and add the service to
`endpoint.services`. For MCLE outside the cluster, start it with `--bind 0.0.0.0
--public-host <name the pods use>` and put that name in `endpoint.url.static`.
