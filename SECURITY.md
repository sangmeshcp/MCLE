# Security policy

## Supported versions

Security fixes are made on `main` and released in the next version. Before 1.0, only the latest
release, including release candidates, receives fixes.

## Scope

MCLE is a local development and test tool. It is designed to run on a developer machine or in a
CI job, bound to `127.0.0.1` by default, and holding no real credentials or data. It does not
check request signatures, and by default it accepts any credentials. Neither of these is a
vulnerability.

Reports we especially want include:

- Ways for a request to reach outside the emulator, such as server-side request forgery (SSRF)
  or reading or writing files beyond the state and CA directories.
- Weaknesses in how the local CA or its keys are created or stored. The CA is trusted by the
  developer's tools.
- Memory-safety problems, crashes or resource exhaustion from crafted requests.
- `MCLE_OIDC_JWKS` accepting a token it should reject.
- Problems in the release supply chain: signatures, provenance or the container image.

Don't expose MCLE on a public network. If you bind it to `0.0.0.0`, anyone who can reach the
port can use the emulator and its management API.

## Reporting a vulnerability

Please don't report security issues in public issues, discussions or pull requests.

Report them privately through
[GitHub private vulnerability reporting](https://github.com/sangmeshcp/MCLE/security/advisories/new).
Please include:

- The affected version or commit.
- Steps or a minimal request sequence that reproduces the issue.
- The impact as you understand it.

We aim to:

- Acknowledge a report within 3 working days.
- Agree on a fix and disclosure timeline within 10 working days.
- Publish an advisory with the fixed release, crediting the reporter unless they prefer
  otherwise.
