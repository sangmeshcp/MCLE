# 0062: IBM's own clients as test dependencies

The owner approved official IBM clients as test-only dependencies, each once confirmed to be
IBM's own. This replaces the IBM rows of [decision 0058](0058-remaining-l1.md) that waited for
one.

## Clients used

All Apache-2.0, published under `github.com/IBM`, pinned in `tests/sdk/go/go.mod` and checked
against the Go checksum database:

| Module | Release | Used for |
|---|---|---|
| `github.com/IBM/cloud-databases-go-sdk` | 0.8.3 | `ibm/clouddatabases` |
| `github.com/IBM/appconfiguration-go-admin-sdk` | 0.10.0 | `ibm/appconfiguration` |
| `github.com/IBM/ibm-cos-sdk-go-config/v2` | 2.3.1 | `ibm/cosconfig` |

`tests/sdk/test_ibm_go_clients.py` runs them. The newest of them needs Go 1.26.6; an older Go
downloads that toolchain. A missing Go fails the tests rather than skipping them. These clients
have no separate floor: the floor job runs the same pinned releases.

## Why not the Python packages

`ibm-cloud-databases` (0.1.0) and `ibm-cos-sdk-config` (2.2.0) are IBM's, but ship only source
whose `setup.py` imports `pkg_resources`. setuptools 82 removed it, so `pip install` fails and
adding either would break the test requirements. `ibm-cloud-databases` also dates from 2021 and
calls `/whitelists`, which the current API names `/allowlists`.

## Left at L1

| Operations | Why |
|---|---|
| `ibm/clouddatabases` `delete_database_user` | The login is not removed from a running database server; the database server engine cannot drop users. |
| `ibm/clouddatabases` `update_database_configuration` | The settings are not applied to a server and the API cannot read them back. |
| `ibm/cosconfig` `update_bucket_config` | `hard_quota` and `firewall` are stored but not enforced, so writes and reads that the real service refuses succeed. |
| `ibm/logs` `Query` | IBM's `logs-go-sdk` covers it, but MCLE scopes logs to the account, not to the instance the endpoint names, so two instances see each other's records and a policy cannot name one. |
| `ibm/logs` `IngestSingles` | No IBM client for log ingestion was found. |
| `ibm/monitoring` (8 operations) | The Prometheus protocol. IBM publishes no client for it, and third-party clients are not used. |

The operations of `ibm/cos` and `ibm/iampolicymanagement` listed in decision 0058 are unchanged.

## What changed in behaviour

The tests found these, now fixed:

- Cloud Databases: default scaling groups are at `/deployables/{type}/groups`; passwords need 15
  characters with a letter and a number; scaling, autoscaling, allowlist, user type and endpoint
  type requests are validated; the allowlist has an entity tag; MongoDB, Elasticsearch, etcd and
  RabbitMQ deployments no longer answer with PostgreSQL connection strings.
- IAM: a policy naming `databases-for-postgresql` (or another database service) now applies, as
  does one on a single deployment addressed by its CRN, on one App Configuration property, or on
  a feature being toggled. Viewer and Reader grant `get_…` and `list_…` actions.
- App Configuration: lists sort by name by default; `rollout_percentage` in a value update is no
  longer ignored; segment rules and field types are validated; all segment and member filters
  apply and paging links keep them.
- COS resource configuration: object and byte counts reflect the bucket, instead of zero.

## Not confirmed against a live cloud

[VERIFY] Status codes and messages of refused requests, the allowlist entity tag, and the step
and range rules for scaling follow IBM's SDK documentation where it states them and are
otherwise MCLE's choice.

## 2026-12-28: telemetry clients

The owner approved (2026-12-28) IBM's official clients for Cloud Logs, Cloud Monitoring,
Activity Tracker Event Routing and Logs Routing, for tests only. Both modules are Apache-2.0,
published under `github.com/IBM`, pinned in `tests/sdk/go/go.mod` and never linked into MCLE:

| Module | Release | Used for |
|---|---|---|
| `github.com/IBM/logs-go-sdk` | 0.5.0 | `ibm/logs` `Query` |
| `github.com/IBM/platform-services-go-sdk` | 0.94.3 | `ibm/atracker` (`atrackerv2`), `ibm/logs-router` (`logsrouterv3`) |

`ibm/monitoring` stays at L1: IBM publishes no client for it, and third-party clients are not
used. `ibm/logs` `IngestSingles` stays at L1: IBM has no ingestion client. The `Query` row under
"Left at L1" is resolved: each instance now keeps its own records, and a policy can name one
(see [decision 0087](0087-ibm-wave-8-part-2.md)).

## 2027-01-01: Event Streams

The owner approved (2027-01-01) `github.com/IBM/eventstreams-go-sdk` 1.4.1 (Apache-2.0) for tests
only. It covers the admin API, so six operations are L2. It has no call for the REST producer, and
IBM publishes no other client for it, so `produce_record` stays at L1.

The API definition that ships with the client showed differences, now fixed:

- `partition_count` wins over `partitions`, and a new topic takes at most 1000.
- `topic_filter` takes `*` wildcards; it matched any part of a name. A regular expression between
  slashes is refused, since MCLE has no regular expression engine for it.
- Lists carry `X-Total-Count` and, with `per_page`, `Link`.
- Errors are `{"error_code", "message", "incident_id"}`, the code being the HTTP status followed by
  the Kafka error.
- An API key is accepted as the password of the user `token`, as the bearer token and in
  `X-Auth-Token`, and its owner's policies apply.

[VERIFY] The `Link` addresses name MCLE's own address, and which Kafka error each refusal carries
follows the Kafka protocol, not a recording.
