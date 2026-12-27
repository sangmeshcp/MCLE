## Summary

<!-- What does this change do, and why? Link the issue it resolves, if any. -->

## Changes

<!-- The notable changes, for reviewers. -->

## Testing

<!-- How the change was verified: Rust tests, SDK tests (with versions), Terraform fixtures (with provider versions). -->

## Checklist

- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo xtask ci` pass.
- [ ] Every new or raised fidelity level is backed by a `verifies(Lx)` test marker.
- [ ] Generated files were regenerated with `cargo xtask`, not edited by hand.
- [ ] User-facing changes are documented in `docs/` and listed in `CHANGELOG.md`.
- [ ] Each added or changed recording under `tests/parity/` was read line by line for secrets and private names.
- [ ] Commits are signed off (`git commit -s`).
