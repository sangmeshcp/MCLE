# 0052 — Workflow engine facades: choices where MCLE differs

Date: 2026-12-22 · Status: accepted (RFC 0012)

## Both

- Values, variables and definitions nest at most 100 deep: they are serialised and dropped
  recursively, and a state import reads at most 128 levels. Past it the execution fails with the
  dialect's payload-limit error (`States.DataLimitExceeded`, `ResourceLimitError`).
- A Google Workflows expression is at most 400 characters, as documented, and evaluates at most
  64 levels deep (operator chains do not count).

## Step Functions

- `GetActivityTask` waits 5 s for a task, not AWS's 60 s, so a test with an idle worker ends.
- `StartSyncExecution` is sent to a `sync-` host by the SDKs; clients turn that off
  (`inject_host_prefix=False`), as with other local endpoints.
- History is capped at 25,000 events and 32 MiB per execution and 128 MiB per sandbox; the
  oldest finished executions lose theirs first.
- JSONata and distributed Map are refused at creation.

## Google Workflows

- YAML is read with `saphyr-parser`, the crate RFC 0013 uses; aliases are refused.
- The `googleapis` connectors are the table in `clouds/gcp/src/flows/compile.rs`; a test checks
  each against the service that serves it. Any other connector, host or function is refused.
- An `http.*` call to a Google API without `auth` gets 401. With or without it, a function is
  called as the workflow's service account, so an internal call is never anonymous.
- Step history is not kept (`stepEntries` is not served); an execution stops after 100,000 steps.
- The executions tests use the REST API directly: `google-cloud-workflows` ships only a gRPC
  client for executions.
