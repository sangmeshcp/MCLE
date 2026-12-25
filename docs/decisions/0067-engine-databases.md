# 0067 — OpenSearch, MemoryDB and Azure MySQL Flexible Server

Date: 2026-12-24 · Status: accepted

## Context

Decision [0059](0059-engine-image-licences.md) found images for these three. They run on
`engines/dbserver`, with HTTP forwarded by `engines/upstream`, as in
[0063](0063-google-data-engines.md).

## Decisions

### OpenSearch Service

- The API model is `api-models-aws` at the revision already pinned in `specs/specs.lock`
  (Apache-2.0). The domain endpoint is a separate MCLE-authored excerpt (`opensearchdata`).
- MCLE is the domain's endpoint and authorises each request; the container runs with the
  security plugin off and listens on loopback only. A local process that finds the port can
  read it without MCLE, as with the Google emulators.
- Images are `opensearchproject/opensearch:3.10.1` and `2.19.9`. OpenSearch 1.x
  domains get no server: serving them with a 2.x engine would be a substitution.
- Elasticsearch domains run OpenSearch 2.19.9, as the owner decided on 0059's question, and the
  log says so whenever one starts. `compatibility.override_main_response_version` makes the
  server report 7.10.2, which Elasticsearch 7 clients expect; OpenSearch 3 dropped the setting,
  so it is not set on an image the user names.
- Departure from 0059: an external server must be `http://`. MCLE has no TLS client for
  forwarding and no trust store among its dependencies.
- An external server cannot keep two domains' indices apart, so it serves the first domain that
  uses it until MCLE stops.
- `discovery.type=single-node` skips OpenSearch's bootstrap checks, so no host
  `vm.max_map_count` change is needed. Disk watermarks are off.
- An unsigned request to a domain endpoint is allowed under `--iam enforce` only where the
  access policy grants everyone, unlike the rest of MCLE, where unsigned calls are not
  restricted: the access policy is what AWS judges such a request by.
- A path that may reach several indices is judged with `*` in place of the index.

### MemoryDB

- A cluster is one node with every hash slot, told the address clients reach it on, so cluster
  clients work unchanged. The image is `valkey/valkey:7.2-alpine` (BSD-3-Clause) for every
  version: a node's announced port can be changed at run time only from 7.0.
- The logins of the cluster's ACL are set on the node over the Redis protocol, not on a command
  line, with passwords as SHA-256 hashes. A login of MCLE's own, with a random password, makes
  the changes; the name `mcle-admin` is reserved.
- User-supplied servers keep their own logins.

### Azure Database for MySQL Flexible Server

- The 2024-12-30 spec is vendored (MIT) at the revision the PostgreSQL one comes from.
- Server stop and restart stop and start the container (`DbServers::control`), so data stays.
- Passwords no longer reach a command line: the environment goes in a file only this user can
  read, and `exec` takes `MYSQL_PWD` from the CLI's own environment.

### Other clouds

- OCI Search with OpenSearch uses an MCLE-authored excerpt, like the other OCI APIs. Its data
  plane is the server itself, without a password, because the security plugin is off.
- Azure and Google Cloud offer no managed OpenSearch of their own. Azure's Elastic offering is
  Elastic's Elasticsearch, which 0059 excludes.
- IBM Cloud Databases for Elasticsearch runs the same server with the same warning. Its
  connection is plain HTTP, and any login is accepted.

### Lifecycle

`dbserver` gained `release_when`, which stops a server once its record is gone (reset, expired
sandbox), and no longer leaks a container released while it was starting. Domains start in the
background and start again after a snapshot is loaded (RFC 0017).

## Verification

SDK tests (boto3 and opensearch-py, latest and floor) run against a stand-in HTTP server and a
stand-in container CLI. The `sidecars` CI job runs an OpenSearch domain, a MemoryDB cluster and
an Azure MySQL server in real containers.
