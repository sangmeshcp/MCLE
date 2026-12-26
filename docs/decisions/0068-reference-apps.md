# 0068 — The reference apps, and the gaps they found

Date: 2026-12-26 · Status: accepted

## Context

DESIGN.md §19.3 asks for one reference app per cloud that uses the services together, and
release gate 5 asks that they pass under `--iam enforce --strict=L2`.

## Decisions

- One directory per cloud, readable alone, with its own Terraform. Only the runner is shared.
- The apps run inside `mcle tf --terraform sh`, because Azure, GCP, OCI and IBM SDKs need the
  HTTPS proxy and CA that `mcle run` does not give.
- The relational database uses the external mode (`MCLE_EXTERNAL_*`), so CI needs only service
  containers. Without a server a local run skips that step loudly; CI may not.
- Where a service cannot call the next, the app does the step itself and its README says so.
  No IAM grant was widened to work around a gap in an app's own services.
- IBM telemetry stays at L1: an L2 claim needs an official SDK test, and MCLE's test
  dependencies have no Cloud Logs or Monitoring client. The IBM app therefore runs under
  `--strict=L2` without telemetry, and then with it under `--iam enforce` alone.

## To verify

Each of these was built without a way to check it against the cloud. **[VERIFY]**

- The GUIDs of the Azure built-in roles added here.
- That deleting a Storage queue message is `messages/process/action`.
- That an Event Grid message delivered to a Storage queue is not base64 encoded.
- The permissions of `roles/parametermanager.parameterAccessor`.
- The IAM permission of Cloud Storage's `projects.serviceAccount.get`.
- The values App Configuration and Event Grid omit when a request does not set them.
- That OCI needs no policy for Notifications to invoke a subscribed function.
- That an IBM Event Notifications webhook may post to a Code Engine function URL without
  authentication.
- IBM's `main.tf` was checked against the provider's documentation and source, not applied:
  the provider could not be downloaded. CI's `reference-apps (ibm)` job is its first run.

## Open questions for the owner

- `mcle run --proxy`, so that an application need not be started through `mcle tf`.
- A test dependency for IBM Cloud Logs and Monitoring clients, to raise them to L2.
