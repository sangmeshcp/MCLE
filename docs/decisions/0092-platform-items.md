# 0092: Platform items left open in DESIGN.md

Date: 2026-12-29. Status: accepted.

## Terraform

- The nightly client canary marks a fixture that needs a newer provider than the floor as N/A
  instead of failing (issue #134).
- State locking is checked against the `s3`, `azurerm`, `gcs` and `oci` backends
  (`tests/terraform/backends.py`). Terraform's S3 backend reads the lowercase proxy variables,
  so the runner sets both spellings.

## Faults

The new kinds are rules of the core; see [fault injection](../testing.md#fault-injection).
`lro_error` reaches the operations that go through the core's operation manager, which today are
Azure ARM's. A connection reset is a real TCP reset for HTTP/1.

## Logs and node labels

- `mcle logs fn` reads the invocation history behind `/_mcle/invocations`.
- A cluster is one k3s node, so it carries the labels of all node pools, and each pool-name label
  holds the first pool's name. OKE documents no pool-name node label, so none is set `[VERIFY]`.

## Signature verification

`MCLE_VERIFY_SIGNATURES=1` adds a pipeline layer per cloud; no SDK or engine interface changed.
Scope and limits are in [Identity](../identity.md#signature-verification). Choices:

- A key or token MCLE does not know is accepted, so that dummy credentials keep working.
- Expiry and clock skew are not checked.
- The layer runs after IAM and injected faults: a call both unauthorised and wrongly signed
  is answered as unauthorised.
- A call MCLE replays with a client's credential (the Kubernetes token checks) carries a random
  per-process marker and is not verified. Calls between services are not verified.
- Each adapter keeps the request target as sent in `x-mcle-signed-target` on signed requests,
  because the path is rewritten for virtual hosts. A function URL handler sees that header
  while the setting is on.
- `[VERIFY]` the native error messages, and the order Azure sorts `x-ms-*` headers in: both
  plain and hyphen-insensitive order are accepted. Account and service SAS string layouts
  follow the official Python SDKs; layouts of service versions they do not produce are not
  tried.

The SDK suite passes with the setting on.

## CI and build tools

- The Gradle plugin compiles in `mcle-testing`'s process handling and has no dependencies.
- The Jenkins step is checked with stand-ins for pipeline steps, the Tekton step script outside a
  cluster. Neither has run on a server `[VERIFY]`, the Jenkins *Library Path* setting included.
- A Rust Testcontainers module would need the `testcontainers` crate, a new dependency, so it was
  not written. The owner left it out on 2027-01-01, and put off plugins that run as separate
  processes (DESIGN.md §6.6) until after 0.3.0.
- The build tool recipes other than Make were run once by hand and are not in CI.

## Pulumi

`examples/pulumi` was run once by hand under `mcle run --proxy` with the AWS provider. It is not
in CI: that would add Pulumi as a test dependency. No other provider or language is claimed.
