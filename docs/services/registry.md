# Container registries

ECR, Artifact Registry, OCI Container Registry and IBM Container Registry share one registry.

## Container registry

`mcle start` serves the OCI distribution API on port 5000, so `docker`, `podman`, `crane`,
`oras` and `helm` can push and pull images. Like Kafka, it uses a free port with `--port 0` and
under `mcle run` and `mcle tf`. The port is `ports.registry` in `/_mcle/info`, and `mcle run`
exports `MCLE_REGISTRY` as `host:port`. Docker treats `localhost` registries as insecure, so
no TLS setup is needed:

```
docker tag app localhost:5000/team/app:v1
docker push localhost:5000/team/app:v1
```

Clients follow the usual token flow: an unauthenticated request gets a `Bearer` challenge
naming `/token` on the registry port, and every request for a token succeeds. A user name or
password that is a sandbox access key selects that sandbox. That includes the token from ECR
`GetAuthorizationToken`, whose password is the caller's access key, so
`aws ecr get-login-password | docker login --username AWS --password-stdin localhost:5000`
logs in to the caller's sandbox. Repositories are created on first push.

ECR's image APIs read the same repositories. `repositoryUri` and `proxyEndpoint` point at the
local registry, and `GetDownloadUrlForLayer` returns a registry URL that needs no credentials.
The other clouds' registry APIs also read the same repositories:

| Cloud | Image path | API |
|---|---|---|
| Azure | `<repo>` | ACR's `/acr/v1` repository, tag and manifest API on the registry port, over HTTPS with the local CA (`azure-containerregistry`) |
| GCP | `<project>/<repository>/<image>` | Artifact Registry `dockerImages`, `packages`, `versions` and `tags`; `registryUri` points at the registry |
| OCI | `mcle/<repository display name>` | `ListContainerImages`, `GetContainerImage`, `DeleteContainerImage`, `RemoveContainerVersion` |
| IBM | `<namespace>/<repo>` | `list_images`, `list_image_digests`, `tag_image`, `inspect_image`, `get_image_manifest`, `delete_image`, `delete_image_tag` |

ECR's registry policy and scanning configuration are stored, and lifecycle policies can be
previewed against the pushed images. Nothing is applied: no image expires or replicates, and
there is no scanner, so `StartImageScan` reports a `FAILED` scan.

See [0035](../decisions/0035-registry.md).
