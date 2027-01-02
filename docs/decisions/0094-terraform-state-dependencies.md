# 0094 — Dependencies between applied Terraform states

Date: 2027-01-01 · Status: accepted

`mcle tf deps` checks the states of applied services for circular and missing dependencies.

- It needs no emulator. Everything it compares is in the states and in `terraform graph`.
- States are linked by identifiers (`id`, `arn`, `self_link`, `crn`) and by `terraform_remote_state`
  outputs. Names are not used: a false cycle that fails a build is worse than a link not seen.
- A state records the transitive dependencies of each resource, without instance keys. The
  configuration is therefore compared by transitive closure, not by direct edges.
- Terraform does not record what a provider's configuration depends on. Such a dependency is never
  reported as missing from the state.
- A security group holds the IDs that separate rule resources wrote into it. A link whose two ends are
  both named by a third managed resource is not counted, and is listed in the report. Links explained
  this way do not explain others, or a shared network would hide every link made through it.
- `dropped` fails and `not-applied` is a note, since an unapplied change is the normal state of a pull
  request. `--exact` is for checking after an apply.
- No output holds an attribute value, including errors from the JSON reader, because states hold
  secrets.
- Loading applied resources into the emulator is not part of this: the emulator gives them new IDs.
