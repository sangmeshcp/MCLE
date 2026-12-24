# 0064: Function containers

- Status: accepted
- Date: 2026-12-24

## Context

[RFC 0009](../../rfcs/0009-container-runtime.md) PRs 1 to 4 put a container backend in
`mcle-runtime` and run functions with it. No container engine was available while it was
written: everything is tested against a stand-in CLI, and the tests with real images are in the
`sidecars` CI job.

## Departures from the RFC

- `ContainerSpec` publishes ports as `(container, host address, host port)`, because standard-port
  database servers need a given address. It has no `privileged` field until the cluster path
  needs one. It adds `working_dir` and `hardened`.
- `Launcher::launch` creates its own listener and returns it, as the address depends on the
  container network.
- No `HostConfig::container_base_url`. The address is known only once the network exists, so the
  launcher rewrites environment values that name the gateway. It is forwarded from the network's
  gateway address by the function host, so the gateway itself gains no listener.
- OCI image functions are included in PR 3, over the Fn contract
  (fnproject/docs, `fn/develop/fn-format.md`), which the RFC had put with the Azure host in PR 8.
  Azure's host is still not built.
- An OCI image reference that was never pushed to MCLE's registry still returns the request
  body without `--sidecars`, as before. Only a pushed image answers the error.
- No runtime image is used unless the user names it or sets `MCLE_RUNTIME_IMAGES=aws`, because
  the owner has not decided question 2 of decision [0059](0059-engine-image-licences.md).
- Database sidecars keep passing their environment as `-e` arguments, as before. Functions use a
  private `--env-file`.
- Networks are recognised by owner from their name (`mcle-fn-<pid>-<n>`, with the label).

## Choices

- Every function image is pulled with a CLI configuration holding only MCLE's registry token, so
  a request naming a private image cannot use the machine's credentials. `run` uses
  `--pull=never`.
- Containers of one instance share one network, with inter-container traffic off on Docker.
  Podman has no equivalent option in use here.
- Connections to the forwarded port are accepted from this instance's containers only, and each
  Runtime API listener from its own container only.
- Functions reach MCLE's management API (`/_mcle`), as process-mode functions already do.

## To verify in CI

- The AWS base images use an already set `AWS_LAMBDA_RUNTIME_API` (the documented entry script
  does), run with all capabilities dropped, and their `provided` images accept
  `/var/task/bootstrap` as entrypoint.
- An `--internal` Docker network reaches the host on its gateway address.
- Podman: the network's gateway, `--env-file` quoting, and pulls from the HTTP registry.
- Docker Desktop and rootless engines are not expected to work: MCLE cannot listen on the
  network's gateway there, and Fn's Unix socket does not cross a virtual machine.
