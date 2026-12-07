# 0042: The documentation site

## Context

The guides in `docs/` read well on GitHub, but there was no searchable site, and the
landing, status, changelog, design and contributing pages live at the repository root,
outside `docs/`.

## Decision

- The site is built with MkDocs and the Material theme, pinned in `website/requirements.txt`.
  It is a CI-only Python tool, like the SDK test dependencies; no Rust dependency is added.
- `website/mkdocs.yml` uses `docs/` as its source, so the Markdown stays readable on GitHub
  and there is one copy of each page.
- `website/hooks.py` adds the root `README.md` (as the home page), `STATUS.md`,
  `CHANGELOG.md`, `DESIGN.md` and `CONTRIBUTING.md` as generated pages. Links that leave
  `docs/` point at those pages or at the file on GitHub, and GitHub alerts become admonitions.
- `.github/workflows/docs.yml` builds with `--strict` on every pull request that touches the
  documentation, and deploys to GitHub Pages from `main`. Broken links fail the build.
- Data-plane guides moved out of `configuration.md` into `docs/services/`, one page per
  capability, with an overview of which services serve a data plane on each cloud.

## Consequences

- The Pages source must be set to GitHub Actions in the repository settings.
- Material for MkDocs is in maintenance until May 2027. Its successor reads the same
  `mkdocs.yml`, so moving later is a tooling change, not a content change.
- Build locally with `pip install -r website/requirements.txt` and
  `mkdocs serve --config-file website/mkdocs.yml`.
