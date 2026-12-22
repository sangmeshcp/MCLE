# RFC 0006: An unmatched service hint is not implemented

- Status: accepted (2026-12-22)
- Author: Sangamesh patil
- Affects: `mcle-gateway` pipeline, AWS, GCP and IBM adapters; amends RFC 0001

## Motivation

RFC 0001 routes across the whole cloud when no installed service matches the request's service
hint. A neighbour then answers for a service MCLE does not have, and the report counts it as
that neighbour's L2 operation: `apigateway`, `scheduler`, `kafka`, `bedrock` and others were
answered by S3, `managedkafka.googleapis.com` by GKE and classic `elb` by ELBv2. A program
making only those calls passed `--strict=L2`.

## Design

A hint that matches no installed service leaves nothing to route. The call takes the existing
not-implemented path (L0), and the report names the service after the hint. Requests without a
hint route as before, so RFC 0001 still holds for them. No SDK or trait changes.

Adapters, not the gateway, make the hint name an installed service.

### What relied on the fallthrough

Method: a temporary log line in the pipeline recorded every unmatched hint, and the operation
that would have answered, during `tests/sdk` with the latest and floor requirement sets. The
manifests' `signing_name`s were then compared with the hosts the adapters parse.

| Cloud | Hint | Found by | Answered by | Fix |
|---|---|---|---|---|
| AWS | none in the SDK tests | log | | |
| Azure | none: hints are data-plane names, which all match | log | | |
| GCP | none in the SDK tests | log | | |
| IBM | `tags` (`tags.global-search-tagging.cloud.ibm.com`), 22 calls per run | log | `globaltagging` | the adapter skips the `tags` label |
| IBM | `ingress`, `ingest` (Logs and Monitoring ingestion hosts) | review | `logs`, `monitoring` | the adapter skips the labels |
| IBM | `logs`, `monitoring`, `metadata` had an empty `signing_name` | review | their own service | set `signing_name` |
| GCP | `oauth2` had an empty `signing_name` | review | `oauth2` | set `signing_name` |
| GCP | `<region>-run`, `content-<service>` | review | the service | the adapter strips the prefix |
| OCI | the adapter gives no hint | | | |

Shared AWS signing names:

- `elasticloadbalancing` serves classic (`Version` 2012-06-01) and ELBv2 (2015-12-01). The
  adapter hints `elb` for classic, which is L0.
- DocumentDB and Neptune sign as `rds` and share its API, so `rds` keeps answering them.
- `dynamodb` (Streams) and `s3` (S3 Control) name a second service by target or host, as
  before.
- `s3express` (directory buckets) is not modelled and is now L0.

GCP regional `<service>.<region>.rep` and `<service>.mtls` hosts, which gave no hint, now hint
the service, so an unmodelled one is L0 there too. Other dotted names (`<bucket>.storage`) and
the shared front doors `www`, `content`, `private` and `restricted` give no hint.

## Alternatives

- **Keep the fallthrough and mark such calls L0:** the client would still get a neighbour's
  answer.
- **A deny list of known services:** every new cloud service would be wrong until listed.

## Migration

A client that relied on a neighbour's answer now gets the native not-implemented error. A real
service host MCLE does not map yet shows up the same way; the fix is an adapter alias.

The Terraform fixtures of AWS, Azure, GCP and OCI reach the emulator by real host names through
a proxy and were not part of the evidence above; the Terraform CI job covers them.
