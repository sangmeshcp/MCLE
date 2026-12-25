# 0059 — Engine and runtime image licences

Date: 2026-12-24 · Status: accepted (research; not legal advice)

## Context

With `--sidecars`, MCLE (Apache-2.0) asks the user's own container runtime to pull and run
upstream images (decision [0037](0037-dbserver.md)). It ships none of them. New engines
(OpenSearch, MemoryDB, Azure MySQL Flexible Server, Spanner, Bigtable, BigQuery) and RFC 0009
(Kubernetes, function runtimes) need more images.

The general reading used below: naming an image that the user pulls is not distributing it, so
a copyleft licence (GPL, AGPL) on unmodified server software puts no condition on MCLE's own
licence. This is an engineering view and a lawyer should confirm it. It stops holding if MCLE
ever bundles, mirrors, re-tags or re-publishes an image, including a CI cache that others can
pull from.

## Summary

| Service | Recommended image | Licence of the software | Verdict |
|---|---|---|---|
| OpenSearch | `opensearchproject/opensearch:3.10.1` (`2.19.9` for 2.x) | Apache-2.0 | use with a note |
| MemoryDB | `valkey/valkey:7.2-alpine`, `8.0-alpine` | BSD-3-Clause | use |
| Azure MySQL Flexible | `mysql:8.4` (`8.0` on request) | GPL-2.0 | use with a note |
| Spanner | `gcr.io/cloud-spanner-emulator/emulator:1.5.63` | Apache-2.0 | use |
| Bigtable | `gcr.io/google.com/cloudsdktool/google-cloud-cli:596.0.2-emulators` | emulator source Apache-2.0; image terms UNVERIFIED | use with a note |
| BigQuery | `ghcr.io/goccy/bigquery-emulator:0.8.1` | MIT | use with a note |
| Kubernetes | `rancher/k3s:v1.37.4-k3s1` | Apache-2.0 | use with a note |
| Lambda runtimes | `public.ecr.aws/lambda/<runtime>` | repository Apache-2.0; image terms UNVERIFIED | use with a note |
| Azure Functions | `mcr.microsoft.com/azure-functions/<lang>:4-…` | image terms UNVERIFIED | external URL only, for now |
| Google function runtimes | none | (buildpacks: Apache-2.0) | avoid: builders, not runtimes |
| OCI Functions | `fnproject/<lang>:<version>` | FDK Apache-2.0; image terms UNVERIFIED | use with a note |
| Elasticsearch | none (7.11 and later) | SSPL / Elastic, plus AGPL in newer releases | avoid |
| Redis 7.4 and later | none | RSALv2 / SSPLv1, plus AGPLv3 from 8.0 | avoid |
| In use: PostgreSQL | `postgres:<major>-alpine` | PostgreSQL Licence | use |
| In use: memcached | `memcached:1.6-alpine` | BSD-3-Clause | use |
| In use: Redis before 7 | `redis:6.2-alpine` | BSD-3-Clause | use |
| In use: MySQL | `mysql:5.7`, `8.0`, `8.4`, `9` | GPL-2.0 | use with a note |
| In use: SQL Server | `mcr.microsoft.com/mssql/server:<year>-latest` | proprietary Microsoft EULA | use with a warning |

No recommended image needs a registry account to pull.

## How this was checked

- LICENSE files were read on `raw.githubusercontent.com`, at the release tag where one is named,
  on 2026-12-24.
- Architectures and compressed sizes (layers summed, MB) come from registry manifests and the
  Docker Hub API on the same day. No image was pulled.
- "(search)" marks a statement seen only in a web search summary because the page is blocked
  here. Treat it as unconfirmed.
- Whatever the main licence, every image also carries operating system packages and libraries
  under their own licences. None was audited layer by layer.

## Images

### OpenSearch

- **Licence:** Apache-2.0 ([3.10.1 LICENSE.txt](https://raw.githubusercontent.com/opensearch-project/OpenSearch/3.10.1/LICENSE.txt)).
  The image is labelled Apache-2.0 and built on Amazon Linux 2023
  ([Dockerfile](https://raw.githubusercontent.com/opensearch-project/opensearch-build/main/docker/release/dockerfiles/opensearch.al2023.dockerfile)).
  Its bundled JDK and plugins were not audited.
- **Pull:** user, CI and default are all fine.
- **Trademark:** naming OpenSearch for compatibility is allowed; no logo, no name that implies
  endorsement (search: [policy](https://opensearch.org/trademark-brand-policy)). No
  competing-service limit in the licence.
- **Image:** amd64 1161, arm64 886. 3.10.1 pushed 2026-12-15; 2.19.9 on 2026-12-16.
- **Notes:** since 2.12 the security demo setup refuses to start without
  `OPENSEARCH_INITIAL_ADMIN_PASSWORD`; `DISABLE_SECURITY_PLUGIN=true` turns it off
  ([entrypoint](https://raw.githubusercontent.com/opensearch-project/opensearch-build/main/docker/release/config/opensearch/opensearch-docker-entrypoint-default.x.sh)).
  Single-node settings and host `vm.max_map_count` are [VERIFY].
- **Fidelity:** the real engine; not the AWS domain features (UltraWarm, fine-grained access
  through IAM, snapshots to S3).
- **Elasticsearch:** AWS OpenSearch Service also offers legacy `Elasticsearch_x.y` versions up
  to 7.10. Serve them with OpenSearch and document the difference. Elasticsearch 7.10.2 source
  is Apache-2.0 outside `x-pack`, but its default binaries are under the Elastic License; 7.11
  is SSPL or Elastic License 2.0; 9.2 adds AGPL-3.0
  ([7.10.2](https://raw.githubusercontent.com/elastic/elasticsearch/v7.10.2/LICENSE.txt),
  [7.11.0](https://raw.githubusercontent.com/elastic/elasticsearch/v7.11.0/LICENSE.txt),
  [9.2.0](https://raw.githubusercontent.com/elastic/elasticsearch/v9.2.0/LICENSE.txt)).
- **External URL:** `MCLE_EXTERNAL_OPENSEARCH_URL=https://user:password@host:9200`.

### MemoryDB (and ElastiCache)

- **What the repository does:** `engines/dbserver` uses `redis:6.2-alpine` below version 7,
  `valkey/valkey:7.2-alpine` for 7 and `valkey/valkey:8.0-alpine` otherwise. MemoryDB should
  use the same mapping.
- **Licences:** Valkey 7.2, 8.x and 9.x are BSD-3-Clause
  ([8.0.14 COPYING](https://raw.githubusercontent.com/valkey-io/valkey/8.0.14/COPYING),
  [7.2.11](https://raw.githubusercontent.com/valkey-io/valkey/7.2.11/COPYING)). Redis up to 7.2
  is BSD-3-Clause ([6.2](https://raw.githubusercontent.com/redis/redis/6.2/COPYING)); 7.4 is
  RSALv2 or SSPLv1 ([7.4.0](https://raw.githubusercontent.com/redis/redis/7.4.0/LICENSE.txt));
  8.0 adds AGPLv3 as a third choice
  ([8.0.0](https://raw.githubusercontent.com/redis/redis/8.0.0/LICENSE.txt)). RSALv2 and SSPL
  restrict offering the software as a service; none of that reaches Valkey or Redis 6.2.
- **Trademark:** Redis is Redis Ltd.'s mark: use it as an adjective for compatibility, with
  attribution (search: [policy](https://redis.io/legal/trademark-policy/)). A Valkey policy was
  not found.
- **Image:** Valkey amd64 17–22, arm64 18–23; 8.0.14 released 2026-12-09. Redis 6.2 amd64 12,
  arm64 12.
- **Fidelity:** real server, but one standalone node: no cluster mode, TLS, ACL users or
  MemoryDB's durable log. Cluster-aware clients need cluster mode [VERIFY].
- **External URL:** `MCLE_EXTERNAL_REDIS_URL`, already supported.

### MySQL

- **Licence:** GPL-2.0 with Oracle's additional permissions and the FOSS exception for the
  client library ([8.4.13 LICENSE](https://raw.githubusercontent.com/mysql/mysql-server/mysql-8.4.13/LICENSE)).
  `mysql` is the Docker Official Image: Oracle Linux 9 slim plus community RPMs
  ([Dockerfile](https://raw.githubusercontent.com/docker-library/mysql/master/8.4/Dockerfile.oracle));
  its build scripts are GPL-2.0.
- **Oracle's registry** (`container-registry.oracle.com/mysql/community-server`) is not needed.
  Its terms could not be read (host blocked); a search summary says the community image is
  under the open source licences inside it. Do not default to it.
- **MariaDB** (`mariadb:11.4`, GPL-2.0, amd64 103, arm64 102) is not recommended: it is a
  different server from the MySQL that Azure runs.
- **Trademark:** MySQL is Oracle's mark; use it descriptively, without logos (search:
  [Oracle guidelines](https://www.oracle.com/legal/trademarks/)).
- **Image:** 8.4 amd64 231, arm64 226, pushed 2026-12-22. 5.7 is amd64 only and not pushed
  since 2023-12; 8.0 is past its April 2026 end of life. Keep both only for requested versions.
- **Fidelity:** real server; no Azure HA, replicas, Entra ID sign-in or server parameters.
- **External URL:** `MCLE_EXTERNAL_MYSQL_URL`, already supported.

### Spanner

- **Licence:** Apache-2.0 ([v1.5.63 LICENSE](https://raw.githubusercontent.com/GoogleCloudPlatform/cloud-spanner-emulator/v1.5.63/LICENSE)).
  The project's README publishes this image. No separate image terms were found.
- **Image:** amd64 64, arm64 61; 1.5.63 pushed 2026-12-23. Maintained by Google.
- **Fidelity:** good for correctness tests
  ([README](https://raw.githubusercontent.com/GoogleCloudPlatform/cloud-spanner-emulator/master/README.md));
  no persistence, IAM or backups, one read-write transaction at a time, no query plans.
- **External URL:** the emulator's gRPC (9010) and REST (9020) addresses.

### Bigtable

- **Software:** the emulator is `bttest` and `cbtemulator` in
  [google-cloud-go](https://github.com/googleapis/google-cloud-go), Apache-2.0
  (header of `bigtable/bttest/inmem.go` at `bigtable/v1.60.1`, 2026-12-15).
- **Image:** the only official one found is the Cloud CLI emulators image. Its Dockerfile
  repository is Apache-2.0
  ([cloud-sdk-docker](https://raw.githubusercontent.com/GoogleCloudPlatform/cloud-sdk-docker/master/LICENSE)),
  but that covers the build files, not the gcloud distribution inside, whose terms were not
  read. The [Service Specific Terms](https://cloud.google.com/terms/service-terms) have a
  general software licence worded for customers; whether it applies to an anonymous pull is a
  question for a lawyer. amd64 444, arm64 385; rebuilt with each CLI release (596.0.2,
  2026-12-24). Google removes tags older than one year
  ([README](https://raw.githubusercontent.com/GoogleCloudPlatform/cloud-sdk-docker/master/README.md)),
  so a pinned default must be refreshed. The arm64 image has no Spanner emulator.
- **Pull:** user and CI pulls are what Google publishes the image for. Default: accepted by the owner.
- **Fidelity:** in memory; serves data, table admin and instance admin APIs; no persistence,
  IAM or replication.
- **Not recommended:** [little_bigtable](https://github.com/bitly/little_bigtable) (Apache-2.0,
  0.2.1, adds SQLite persistence) has no official image that was found.
- **External URL:** the address of any emulator, for example `cbtemulator` built from the
  Apache-2.0 source. This avoids the image terms.

### BigQuery

- **No official emulator:** none is in the Cloud CLI emulators image's component list, and the
  community project says Google has none
  ([README](https://raw.githubusercontent.com/goccy/bigquery-emulator/main/README.md)).
  Google's own documentation could not be read.
- **Licence:** MIT ([v0.8.1 LICENSE](https://raw.githubusercontent.com/goccy/bigquery-emulator/v0.8.1/LICENSE)).
  Built on Debian bookworm.
- **Image:** amd64 93, arm64 91. 0.8.1 released 2026-06-13. One maintainer; calls itself beta.
- **Fidelity:** client libraries and `bq` work for much of the API; no IAM, row access
  policies, copy jobs, external tables, snapshots or ML
  ([matrix](https://raw.githubusercontent.com/goccy/bigquery-emulator/v0.8.1/docs/feature-support.md)).
- **External URL:** its REST (9050) and Storage gRPC (9060) addresses.

### Google trademarks (Spanner, Bigtable, BigQuery)

Use the names only to say what is emulated ("compatible with"), add no logo, and do not imply
endorsement (search: [brand rules](https://about.google/brand-resource-center/rules)).

### Kubernetes

- **k3s:** Apache-2.0 ([tag LICENSE](https://raw.githubusercontent.com/k3s-io/k3s/v1.37.4%2Bk3s1/LICENSE)),
  Alpine based, image labelled Apache-2.0. amd64 93, arm64 85; pushed 2026-12-16. The
  `latest` tag is stale, so pin a version. Needs `--privileged`. It is real Kubernetes without
  the cloud's controllers. The further images k3s pulls while running were not checked.
  External URL: the user's own kubeconfig.
- **kind** (`kindest/node:v1.37.0`): Apache-2.0 project, amd64 388, arm64 355, 2026-08-26. Not
  recommended: several times larger and designed to be driven by the `kind` tool.
- **Trademark:** "Kubernetes" is a Linux Foundation mark; describe compatibility only.

### Function runtimes

- **Lambda:** the [base image repository](https://raw.githubusercontent.com/aws/aws-lambda-base-images/main/LICENSE)
  and the [runtime interface emulator](https://raw.githubusercontent.com/aws/aws-lambda-runtime-interface-emulator/main/LICENSE)
  are Apache-2.0. The repository holds layer snapshots, so the Amazon Linux and language
  runtime licences inside still apply. ECR Public terms were not read, and anonymous pull
  limits are [VERIFY]. `python:3.13` amd64 204, arm64 200; `provided:al2023` 43, 42; pushed
  daily. Closest to the real runtime; no Lambda limits or IAM of its own. AWS marks: describe
  compatibility only (search: [guidelines](https://aws.amazon.com/trademark-guidelines)).
- **Azure Functions:** the [host](https://raw.githubusercontent.com/Azure/azure-functions-host/dev/LICENSE.txt)
  and the [old image sources](https://raw.githubusercontent.com/Azure/azure-functions-docker/dev/LICENSE)
  are MIT, but the image sources moved to a private repository in May 2025
  ([README](https://raw.githubusercontent.com/Azure/azure-functions-docker/dev/README.md)).
  The registry's terms say artifacts carry their own licences (search:
  [MCR terms](https://mcr.microsoft.com/en-us/terms-of-use)); none was read for these images.
  amd64 only (`python` 722, `node` 439), monthly updates. RFC 0009 puts this runtime last.
- **Google:** `gcr.io/buildpacks/builder` (amd64 227) is a build tool from an
  [Apache-2.0 project](https://raw.githubusercontent.com/GoogleCloudPlatform/buildpacks/main/LICENSE),
  not a runtime to invoke. If functions need a container, assess official language images with
  Google's Functions Framework.
- **OCI (Fn):** [fdk-python](https://raw.githubusercontent.com/fnproject/fdk-python/master/LICENSE)
  and the [Fn server](https://raw.githubusercontent.com/fnproject/fn/master/LICENSE) are
  Apache-2.0. The `fnproject/python:3.12` image installs packages with `microdnf` from an
  Oracle Linux 9 base; no licence file for the image was found. amd64 122, arm64 119, built
  2026-10-15. Other languages were not checked.

### Images already in use

- **PostgreSQL**: PostgreSQL Licence ([REL_16_10](https://raw.githubusercontent.com/postgres/postgres/REL_16_10/COPYRIGHT)).
  Fine.
- **memcached**: BSD-3-Clause ([1.6.40](https://raw.githubusercontent.com/memcached/memcached/1.6.40/LICENSE)).
  Fine.
- **Redis 6.2 and Valkey**: fine, as above.
- **SQL Server**: proprietary. The MIT licence on
  [mssql-docker](https://raw.githubusercontent.com/microsoft/mssql-docker/master/LICENSE)
  covers its build files only. The
  [image page](https://hub.docker.com/_/microsoft-mssql-server) says `ACCEPT_EULA=Y` confirms
  acceptance of the licence, and that Developer edition is for development and test, never
  production. `engines/dbserver` sets `ACCEPT_EULA=Y` itself, so the user accepts nothing
  explicitly; a warning and the docs say so. Local and CI
  testing are within the stated use. amd64 only (485 for 2022).

## Docker Hub limits

Anonymous pulls are limited per address (search: 100 per 6 hours,
[usage](https://docs.docker.com/docker-hub/usage/pulls/)), which shared CI runners can reach.

## Owner decisions (2026-12-24)

- **SQL Server:** MCLE keeps passing `ACCEPT_EULA=Y`. It logs a warning about the licence before
  it starts the container, and `docs/services/databases.md` says the same.
- **Bigtable:** default to Google's Cloud CLI emulators image now, without waiting for a review
  of its terms. The docs name the image and say that its terms are Google's.

## Open questions for the owner

1. Have a lawyer confirm the "naming is not distributing" reading, including for GPL servers.
2. Allow images whose own terms are unread (Lambda, Fn) as defaults? **Decided 2026-12-25:**
   Lambda yes. Fn and Azure Functions stay open until their terms are read.
3. Elasticsearch engine versions on OpenSearch Service: serve with OpenSearch? **Decided
   2026-12-25:** yes, with a warning in the log (decision [0067](0067-engine-databases.md)).
