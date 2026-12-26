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
- Only the AWS provider is wired up. `azurerm` and `google` need their own settings.
