# 0071: Fidelity report, budgets and provider acceptance tests

## Context

People choosing an emulator ask how much of a service works and how anyone knows. STATUS.md lists
levels, but not what proves them, and the targets of DESIGN.md §1.4 were only partly checked.

## Decision

- `cargo xtask status` writes `docs/fidelity.md`: per service, operations modelled, functional,
  proved with an official SDK, and the Terraform types with a passing fixture. All are counted from
  manifests, `verifies(Lx)` markers and fixtures, so the page cannot drift from the code.
- **No single score.** A score needs weights, and any choice of ours would be arbitrary. `mcle run
  --strict` answers the real question for one program.
- The `startup-budget` job starts 16 release instances and fails above 150 ms to ready or 80 MB
  idle. On the machine used to write it, the slowest took 39 ms and the largest held 24 MB.
- `tests/acceptance/run.py` builds a pinned Terraform provider and runs its own acceptance tests
  against MCLE. `.github/workflows/acceptance.yml` does so nightly. **It reports and does not
  gate**: these tests expect a real account, and some check things MCLE leaves out on purpose.
- The provider's code is MPL-2.0. It is fetched, built and run, and never copied here.

## Consequences

- A release's fidelity page is the one in its tag.
- Failures from the nightly run are leads: each is fixed with an SDK test or a fixture of our own,
  or recorded as a known gap.
- The first run found that SNS topics had no `Owner` and that DynamoDB tables and indexes reported
  the wrong warm throughput or none. Both are fixed.
- The runs of IAM and S3 found more: no IAM groups, tags or policy versions, few AWS managed
  policies, objects without their encryption and no bucket region. All are fixed. A DynamoDB test
  found that two index changes made at once could undo each other, also fixed.
- After the fixes 63 of 76 IAM tests and 56 of 69 S3 tests pass. The rest need what is left out.
- Left out for now: IAM SAML providers, server and signing certificates, SSH keys, virtual MFA
  devices and service-specific credentials; S3 directory buckets (which also
  fails five tests that list bucket settings), metadata tables and ABAC; and
  DynamoDB replicas, which are refused. An access key's last use is not tracked.
- AWS managed policy documents are approximations written for MCLE, not copies. A name MCLE does
  not know is refused with `NoSuchEntity`.
- The SQS tests that import a queue keep failing, on purpose. The provider imports only
  `https://sqs.<region>.…` addresses, and MCLE returns local ones: some SDKs send their requests
  to the address of the queue, which would then be the real AWS. Importing by the AWS address
  works.
- Only the AWS provider is wired up. `azurerm` and `google` need their own settings.
