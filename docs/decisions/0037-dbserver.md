# 0037 — Database and cache servers

Date: 2026-12-07 · Status: accepted

Managed database and cache services need a server that speaks the real wire protocol.
Reimplementing PostgreSQL, MySQL, SQL Server or Redis is out of scope, so MCLE provides
endpoints from real servers. The `engines/dbserver` engine owns this; facades call it when a
server is created or deleted.

## Decision

- **Two sources.** An external server per engine (`MCLE_EXTERNAL_<ENGINE>_URL`), or a
  container per created server (`--sidecars <cli>`). External servers win when both are set.
  With neither, `ensure` returns nothing and facades keep their control-plane-only behaviour,
  so the default path needs no Docker (DESIGN §15.1).
- **Lifecycle.** Containers are labelled with `mcle.sidecar`, the owning process id and the
  resource key. They are removed on delete, on shutdown, and at the next start when their
  owner process is gone. A failed start removes the container and fails the create.
- **Readiness.** A protocol probe per engine (PostgreSQL SSLRequest, MySQL greeting, TDS
  PRELOGIN, Redis PING, memcached `version`), not a log match. If the container exits, the
  error carries its logs.
- **Addresses.** APIs with a port field get a free port on `127.0.0.1`. APIs without one
  (Azure PostgreSQL, Azure SQL, Cloud SQL) get a distinct loopback address on the standard
  port on Linux, returned as the host name.
- **Credentials.** The administrator login from the create request becomes the superuser.
  SQL Server requires a strong `sa` password, so MCLE generates it and creates the requested
  login with `CHECK_POLICY=OFF` and `sysadmin`.
- **Images.** Upstream images, chosen by the requested version. Redis 7 and 8 use Valkey
  images because Redis 7.4 and later changed licence. Every image can be overridden.
- **Scope.** Databases and users are created by `docker exec` with the server's own client.
  TLS, replicas, failover, backups and parameter groups are control plane only.

## Consequences

- AWS RDS starts a server per standalone instance and per Aurora cluster. Cluster members and
  read replicas share their cluster's or source's server.
- IBM Cloud Databases servers are started by the resource controller, which provisions the
  instance, and are shared with the Cloud Databases API. The helpers live in `mcle-cloud-ibm`
  (`databases`), so neither service depends on the other.
- The sidecar tests run in their own CI job with Docker; the default jobs do not need it.
