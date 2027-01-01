# 0093 — Seed files for five clouds, Terraform module tests

Date: 2026-12-31 · Status: accepted

## Seed files (DESIGN.md §15.6)

- A seed sends each cloud's own requests to MCLE, with the service's real host name. No service
  gained an operation for it, and services and engines know nothing of seeds.
- The document is read into typed structures that refuse unknown keys, before anything is created.
  Earlier versions ignored them in seed files, so a misspelt key passed silently.
- **Seeds skip IAM.** Most evaluators allow everything until the first policy exists and then deny
  whoever holds none, so under `--iam enforce` a seed's first grant would have refused its second.
  The host process gives the gateway a random key (`Gateway::set_owner_key`), and requests that carry
  it in `x-mcle-owner` are not judged. The key is made anew at each start and never printed.
  Generic `requests` do not carry it: they are judged as the caller they name.
- A document sent to `/_mcle/seed` cannot name local files, since the sender may not be on the
  machine.
- YAML is read with `saphyr-parser`, already used for CloudFormation, instead of a partial parser of
  our own. Flow lists and block text with blank lines now work.

## Terraform module tests (DESIGN.md §17.4, §17.6)

- `integrations/go/mcletf` supplies the values for Terratest's `terraform.Options` and does not
  import Terratest. It keeps one `mcle run --proxy` alive for a test; `mcle tf` ends its emulator with
  each command, so a test could not look at resources between `apply` and `destroy`.
- Module upgrades restore a snapshot into a second emulator, so the plan is made against the state
  the released version left.
- Crossplane: only the AWS provider takes an endpoint in its `ProviderConfig` (v2.11.0). Azure
  (v3.0.0), Google Cloud (v3.2.0), OCI (v2.2.1) and the community IBM provider (v0.6.0) have none, so
  there are manifests for AWS alone. They were checked against the provider's CRDs, not on a cluster.
