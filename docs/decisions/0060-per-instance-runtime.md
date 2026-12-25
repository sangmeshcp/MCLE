# 0060: Per-instance function host and sidecars

- Status: accepted
- Date: 2026-12-24

## Context

[RFC 0016](../../rfcs/0016-per-instance-runtime.md) moves the function host and the database
sidecars onto `Host` with `Host::extension`. Implementing it needed choices the RFC does not
cover.

## Decision

- `Host` has a new public field, `extensions`, as its other parts are public fields that
  `mcle-core` fills in.
- Stopping an embedded instance calls `Functions::shutdown`, which waits for warm workers to
  exit, and `DbServers::shutdown`. A sandbox client can outlive the instance and keep the host.
- Six facades subscribed to the event bus with a strong reference to themselves, so their host
  was never freed. They now hold the reference weakly.
- Loopback addresses of standard-port servers are one set for the process.
- A sidecar's owner label stays the process ID, so an instance never reaps the containers of
  another one in the same process.
