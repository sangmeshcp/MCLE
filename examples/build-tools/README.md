# MCLE in build tools

One recipe per tool: a test target wrapped in `mcle run`, which starts a private instance,
gives the command its settings and stops it. [check.sh](check.sh) stands in for your tests.
`mcle` must be on `PATH`.

| Tool | File | Run it from its directory | Tried with |
|---|---|---|---|
| Make | [make/Makefile](make/Makefile) | `make test` | GNU Make, in CI |
| Just | [just/justfile](just/justfile) | `just test` | just 1.60 |
| Turborepo | [turborepo](turborepo) | `turbo run test` | turbo 2.11 |
| Nx | [nx](nx) | `npm install && npx nx run recipe:test` | nx 24.2 |
| Pants | [pants](pants) | `pants run :test` | Pants 2.27 |
| Buck2 | [buck2](buck2) | `buck2 run //:test -- ../check.sh` | the `latest` release of 2026-12-29 |
| Bazel | [integrations/bazel](../../integrations/bazel) | `bazel test` | not yet run |

Only the Make recipe runs in CI; the others were each run once by hand.

- `--port 0 --kafka-port 0` take free ports, so that parallel targets do not collide.
- `--strict=L1` fails a run that relied on an operation MCLE does not emulate; `L2` is stricter.
- Turn the tool's result cache off for these targets, as the recipes do: the emulator's state
  is not one of the inputs a cache keys on.
- Buck2's bundled prelude may name cells your project lacks, which is why `.buckconfig` aliases
  `fbsource`.
