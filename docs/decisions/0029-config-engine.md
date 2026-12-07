# 0029 — The config engine

Date: 2026-12-06 · Status: accepted

Configuration services on every cloud now share one engine, `engines/config`. Facades map
their resources onto it and keep only shape mapping.

## Decision

### The engine

- **Items and revisions.**
  - An item is a named value with ordered revisions.
  - A revision has a version number, value, content type, tags, labels, ETag, modification
    time and facade metadata.
  - A history limit drops the oldest revisions. If the oldest one carries a label, the write
    fails with `HistoryFull` instead.
- **Preconditions.** `IfMatch` and `IfNoneMatch` take an ETag or `*`. A locked item refuses
  writes and deletes.
- **Labels.** Version labels move between revisions, as SSM parameter labels do.
- **Lookups.** By latest, version number, label, or the revision current at a time.
- **Deletion.** `delete` is soft, so history stays readable. `purge` removes the item. Single
  revisions can be dropped or edited in place.
- **Snapshots.** Named, immutable sets of revisions, with facade metadata and their own ETag.
- **Filters.** `glob` (`*` wildcards, `\` escapes) and `split_filter` (unescaped commas)
  implement Azure-style key and label filters.

### Facades

- **AWS Systems Manager parameters (L2).**
  - Versions, `name:version` and `name:label` selectors, labels (at most 10 per version), and
    history.
  - At most 100 versions. A labelled oldest version fails the write with
    `ParameterMaxVersionLimitExceeded`.
  - Tiers and value limits, `DataType`, and tags.
  - `SecureString` values are sealed with the KMS engine, under `alias/aws/ssm` or a customer
    key.
  - `/aws/reference/secretsmanager/<id>` reads the secrets engine.
  - Paths, recursion and the `ParameterFilters` and legacy `Filters` of `GetParametersByPath`
    and `DescribeParameters`.
  - Parameters stored generically by earlier versions move to the engine on first read.
- **AWS AppConfig and AppConfig Data (L2).**
  - Applications, environments, configuration profiles and deployment strategies, including
    the predefined `AppConfig.*` strategies.
  - Hosted configuration versions are engine revisions. `Latest-Version-Number` and
    duplicate `VersionLabel` conflicts are checked, and feature-flag documents are validated.
  - Deployments complete at once. Their content comes from a hosted version, an
    `ssm-parameter://` parameter or a `secretsmanager://` secret.
  - AppConfig Data sessions use stateless tokens. A poll returns the latest complete
    deployment, an empty body when nothing changed, and evaluated flag values for feature
    flags.
- **Azure App Configuration (L2).**
  - The data plane is served at `<store>.azconfig.io`. Requests signed with HMAC-SHA256
    (connection strings) are routed to it on any host.
  - Key-values with labels, ETags (`If-Match`, `If-None-Match`, 304 responses), read-only
    locks, revisions, and `Accept-Datetime` time travel.
  - Key, label and tag filters, `$Select`, and paging with `@nextLink`, `Link` headers and
    page ETags.
  - Snapshots, with `key` and `key_label` composition, retention, archive and recover, and
    the create operation polled through `Operation-Location`.
  - ARM: `configurationStores` with endpoints, access keys and connection strings, name
    availability, replicas, and `keyValues`. ARM key-values share the data plane's engine
    items.
- **Google Cloud Parameter Manager (L2).**
  - Parameters in `UNFORMATTED`, `JSON` or `YAML` format, with labels and filters.
  - Named versions are engine revisions. JSON payloads are validated, versions can be
    disabled, and a parameter with versions cannot be deleted.
  - `render` replaces `__REF__(//secretmanager.googleapis.com/...)` with the payload of the
    secret version, read from the secrets engine.
- **IBM App Configuration.**
  - The admin API (L1): environments, collections, segments, features and properties.
  - Features and properties exist in every environment. Values and state are per
    environment.
  - Value types are checked against `BOOLEAN`, `NUMERIC` and `STRING` (`TEXT`, `JSON`, `YAML`).
  - The configuration document the client SDKs fetch is at L2. The client SDK evaluates
    segment rules against it.
- **OCI.** OCI has no separate configuration service; Vault secrets cover it.

## [VERIFY]

- **AWS.**
  - `AllowedPattern` is stored but not enforced; `regex` is not on the dependency list.
  - `SecureString` blobs are sealed with the parameter ARN as authenticated data. They do not
    decrypt through the KMS `Decrypt` API.
- **Azure.**
  - HMAC signatures are not verified; any connection-string secret is accepted.
  - The store a request addresses is the first label of its host. A store created through
    ARM and one used only on the data plane share data when their names match.
- **GCP.** The JSON reference form follows the product documentation
  (`"__REF__(//secretmanager.googleapis.com/...)"`). A quoted reference is accepted too.
- **IBM.**
  - Creating a feature or property copies it to every environment. In the other environments,
    a feature starts disabled.
  - The admin API has no Python SDK, so its operations stay at L1. Rust tests cover them.
  - The client SDK floor is 0.5.2, the first release with relay-proxy endpoints. Earlier
    releases send IAM requests to a fixed host.

## Not yet

- **AWS.** `/aws/service/*` public parameters, parameter policies, AppConfig extensions,
  `ValidateConfiguration`, and gradual deployments.
- **Azure.** Soft-deleted stores and purge, private endpoint connections beyond records, and
  key-value import and export.
- **GCP.** Templates, KMS-encrypted parameters, and YAML validation.
- **IBM.** Change requests, rollout phases, the analytics and usage endpoints, and the
  WebSocket update channel.
