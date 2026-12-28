# 0086: OCI, wave 8, part 2

Date: 2026-12-28. Status: accepted.

The second half of the OCI work in 0081: the operations the official SDK and the Terraform
`oci` provider call most, for services MCLE already served in part.

## Decisions

- **Pre-authenticated requests** need no change to the gateway or `mcle-sdk`. The access URI
  is `/p/mclepar-<sandbox>-<random>/n/{namespace}/b/{bucket}/o/...`: the OCI adapter reads the
  sandbox from the token, and the service checks a stored hash of it, the access type and the
  expiry. Reads, writes and listings through it are anonymous.
- **Storage tiers**: buckets are Standard or Archive, objects Standard, InfrequentAccess or
  Archive. An archived object cannot be read until restored; `RestoreObjects` is immediate.
- **Records, not behaviour**: Autonomous Database (and its backups and wallet), instance pools
  and configurations, custom images, private DNS, steering policies, cluster add-ons, virtual
  node pools, load balancer routing policies, cipher suites and ICMP settings, tag defaults,
  network sources and alarm suppressions. Each service lists this under known gaps.
- **Refused, not ignored**: queue consumer group filters, SSH key secret generation,
  multipart upload through a pre-authenticated request, attaching load balancers to an
  instance pool.
- **Resolvers** are made for a VCN when first read, as OCI has one per VCN and no create call.
- **Permission paths** (`xtask`): a `permissions` entry may read a list from an OpenAPI request
  body that the excerpt describes, so bulk delete is checked object by object.

## Not done

- KMS key replicas, backups and automatic rotation; NoSQL table replicas.
- `UpdateUserState`, `UpdateUserCapabilities`, unified agent configuration, `ListServices`
  in Logging, `RetrieveDimensionStates`, Autonomous Database restore and clone.
- The policy families `cluster-family` and `queue-family` grant nothing, as before this work;
  policies must name the individual resource types.

## [VERIFY]

- The access URI form of pre-authenticated requests over a prefix or any object; the status
  of a denied one (404).
- The code and status for reading an archived object (409 `NotRestored`) and the bounds of a
  restore's hours.
- IAM permission names of the new operations, taken from OCI's naming and not from a
  published catalog (queue consumer groups use `QUEUE_*`).
- The work request entity type of connect harnesses (`connect_harness`), and the validation
  state of an API in `lifecycleDetails` (`Valid`), both as the Terraform provider accepts them.
- Whether virtual node pools and add-ons require an enhanced cluster (MCLE does not ask).
