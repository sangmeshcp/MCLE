# 0035 — The registry engine and OCI distribution server

Date: 2026-12-06 · Status: accepted

Container images are kept by `engines/registry` and served by `wire/oci-distribution`, which
implements the OCI distribution API. Cloud registry facades read and write the same
repositories.

## Decision

- **Port.** DESIGN.md §7 places the registry on the HTTP port under `/v2/`. The gateway routes
  every path but `/_mcle` to the cloud adapters, so serving `/v2/` there would mean changing
  core. The registry is a wire server instead, like Kafka and AMQP:
  - It listens on port 5000, the conventional registry port, or on a free port under the
    same rules.
  - `--registry-port` (`MCLE_REGISTRY_PORT`) and `--no-registry` (`MCLE_NO_REGISTRY`)
    control it.
  - A connection that opens with a TLS handshake gets the local CA certificate.
- **Engine.**
  - Blobs are stored once per sandbox, by digest. Only `sha256` and `sha512` digests are
    accepted, and a blob is checked against its digest before it is kept.
  - Uploads are resumable: chunks must arrive in order.
  - A repository holds its manifests by digest and its tags, and is created on first push.
  - An image manifest is refused while its config or layers are missing, and an index while
    its manifests are missing.
  - Deleting a manifest by digest removes its tags. Deleting by tag removes only the tag.
  - The referrers API lists manifests whose `subject` is the given digest, filtered by
    `artifactType` if asked.
- **Auth.** This is the Docker token flow:
  - A request without credentials gets `401` with a `Bearer` challenge naming `/token` on
    the registry.
  - `/token` issues a token for the sandbox that its credentials select, or for the default
    sandbox.
  - A Basic user name or password that is a sandbox access key also selects that sandbox
    directly.
  - ACR's `/oauth2/exchange` and `/oauth2/token` issue the same tokens.
  - A `token` query parameter is accepted in place of credentials, for presigned layer URLs.
- **Endpoint.** The server records `host:port`, with the host taken from the public base URL,
  so facades can return it.
- **ECR.**
  - Repository records stay generic CRUD, and images are the engine's, under the repository
    name.
  - `repositoryUri` is `host:port/name`.
  - `GetAuthorizationToken` returns `AWS:<access key>`, so a `docker login` with it selects
    the caller's sandbox.
  - `DeleteRepository` without `force` fails with `RepositoryNotEmptyException` while images
    remain.
  - `PutImage` and the layer upload API write through the engine, with ECR's error codes.

- **Other clouds.**
  - Azure: `/acr/v1/` on the registry port serves ACR's data-plane API. Changeable attributes
    are kept with the repository. There is no ACR management service yet, so `loginServer` is
    not set anywhere.
  - GCP: Artifact Registry images live under `<project>/<repository>/<image>`. Package ids are
    the image name with `/` written `%2F`, as the real API does. Versions are digests.
  - OCI: images live under `<namespace>/<display name>`, with the namespace `mcle` that
    `GetNamespace` returns. An image OCID encodes its repository and digest, so no extra record
    is kept. `ListContainerRepositories` returns a collection with counts, as the SDKs expect.
  - IBM: images live under `<namespace>/<repo>` and are listed only for the account's
    namespaces in the registry the request's host names. Deleting a namespace deletes its
    images.
  - The token challenge carries `scope`, which the ACR client requires.

## Consequences

- Repository names are shared by every cloud and region in a sandbox: an ECR repository `web`
  and an image pushed to `localhost:5000/web` are the same repository.
- Image scanning, replication, pull-through caches and lifecycle policies are not run.
- The minimum tested `oras` client is 0.2.38.
