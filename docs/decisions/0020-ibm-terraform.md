# 0020 — Running the IBM-Cloud/ibm provider against MCLE

Date: 2026-12-03 · Status: accepted

## Decision

- **Endpoints.** The provider keeps its public `*.cloud.ibm.com` and `*.appdomain.cloud`
  endpoints, and the harness's CONNECT proxy (0017) tunnels them to the emulator. The
  provider block uses the API key `mcle`, which the IAM token endpoint exchanges for a token.
- **Routing by host.** Several IBM APIs share paths: `/v2/...` and `/v1/...` mean different
  things on different hosts. `mcle_cloud_ibm::api_host` names the service a host addresses:
  the first label that is not a region, an instance id or a qualifier such as `api`. For
  example, `us-south.kms.cloud.ibm.com` is `kms`. A service declares that name as its
  `signing_name`, and the gateway then routes the host's requests only among those services.
  Requests with no host the adapter recognizes still route by path.
- **Spec excerpts.** IBM publishes no redistributable OpenAPI, so each service is an
  MCLE-authored excerpt in `specs/ibm/api/<service>.json`. Its operation ids follow the IBM
  Go SDK the provider uses.
- **Records.** `mcle_cloud_ibm::records` stores JSON documents per kind and id, with a locked
  read-modify-write (as for OCI in 0019). Services shape their own bodies; IBM APIs differ
  too much for one shape.
- **Platform services the provider needs first.**
  - Resource Manager: resource groups. Every account has a `Default` group.
  - Global Catalog: the services MCLE provisions, with their plans and deployments, in
    `mcle_cloud_ibm::catalog`. Ids are readable (`kms-tiered-pricing`).
  - Resource Controller: instances and keys. A deleted instance or key stays readable with
    `state: removed`, as on IBM Cloud. The provider waits for that state, and treats a 404 as
    a pending delete. Instances that earlier versions stored as generic CRUD records move to
    the new store when the service is first used.
  - Global Tagging and Global Search: the provider attaches tags by CRN and reads them back
    through search.
  - IAM Policy Management: `/v2/policies` and `/v2/roles`. A policy is stored once and served
    in both the v1 and v2 shapes.
  - User Management: an empty user list. MCLE callers are service IDs and trusted profiles.
- **VPC Infrastructure** (`*.iaas.cloud.ibm.com/v1`) is one table of resource kinds with
  shared create, read, list, update and delete. Each kind has its own validation.
  - A VPC comes with a default network ACL, security group and routing table. With automatic
    address prefixes, it also gets one `/18` prefix per zone. Subnets sized by
    `total_ipv4_address_count` take the first free aligned block of their zone's prefix.
  - Resources settle immediately: `available`, `running`, `active` and `stable`.
  - Deleting a resource that something still uses fails with `409`. Examples are a subnet with
    instances, a pool that is a listener's default, or a VPC with subnets.
  - Instances create a boot volume and network interfaces. Deleting the instance removes the
    boot volume and frees any attached data volumes. Subnet reserved IPs and security group
    targets are worked out from instances and load balancers; they are not stored.
  - Images, instance profiles, volume profiles and load balancer profiles are a fixed
    catalogue.
- **Instance-scoped services** find their Resource Controller instance by GUID. Key Protect
  takes it from the `bluemix-instance` header; Secrets Manager from the host name
  (`<guid>.<region>.secrets-manager.appdomain.cloud`). A new instance's `extensions` give
  the endpoints the provider reads. A request for an unknown or deleted instance gets `404`.
  - Key Protect: keys and key rings. Every instance has a `default` ring. A deleted key stays
    readable with state 5 (destroyed), as on IBM Cloud. Wrapped ciphertext carries the key id,
    so only the key that wrapped a value can unwrap it. Standard (extractable) keys return
    their payload.
  - Secrets Manager: secret groups and `arbitrary`, `username_password` and `kv` secrets, with
    versions (`current`, `previous`). Other secret types return `501`.
- **Code Engine**: projects, apps and jobs. They become ready at once. Updates check
  `If-Match` against the entity tag and return `412` when it is stale. Each app update makes a
  new revision. Fields the provider treats as input only, such as `resource_group_id` and
  probes, are returned only when the request set them.
- **Container Registry**: namespaces per regional registry (`us.icr.io`, `de.icr.io`, ...).
  A namespace name is global within a registry: another account's name gets `409`.
- **DNS Services**: zones, resource records and permitted networks. Zone ids are
  `<zone name>:<uuid>`, as on IBM Cloud; the provider takes a record's short name from its
  FQDN using that prefix. A zone is `PENDING_NETWORK_ADD` until it has a permitted network.
- **Activity Tracker Event Routing**: targets and routes. Endpoint credentials such as
  `api_key` are accepted but never returned. A target that a route uses cannot be deleted.
- **Event Notifications**: destinations. The SDK sends them as `multipart/form-data`; the IBM
  adapter decodes form bodies, parsing parts sent as `application/json`.
- **Transit Gateway**: gateways and their connections. A gateway that still has connections
  cannot be deleted.
- **Cloud Object Storage**: the S3 API (`s3.<location>.cloud-object-storage.appdomain.cloud`)
  and the resource configuration API (`config.cloud-object-storage.cloud.ibm.com`). They are two
  services, `cos` and `cos-config`; the IBM adapter names both from the host. Both read the same
  bucket records.
  - S3 requests use the `ibmS3` protocol: XML bodies and XML errors. A body that is not XML
    reaches the service as raw bytes (object data).
  - Buckets belong to the instance in `ibm-service-instance-id`. The location constraint is
    `<location>-<storage class>`, and `ListBucketsExtended` returns it.
  - Buckets support versioning, lifecycle, protection (read back as `COMPLIANCE`) and object
    lock. Objects support put, get, head, delete and version listing. A bucket that still has
    objects cannot be deleted.
- **VPC additions**: user-created subnet reserved IPs, listed with the addresses that
  instances and load balancers hold, and load balancer pool members. Deleting a subnet or a
  pool also deletes these children.
- **IAM refresh tokens**: the token endpoint issues signed refresh tokens and accepts the
  `refresh_token` grant. The provider's COS client starts from an already expired token and
  refreshes it at once; before this grant worked, that client retried without end.
- **Account id**: the default account is now `6d636c65000000000000000000000000`. The provider
  checks that COS instance CRNs contain a 32-hex account id.
- **CA bundle**: the runner sets `AWS_CA_BUNDLE` to the same bundle as `SSL_CERT_FILE`. The
  COS SDK is derived from the AWS SDK, and when `AWS_CA_BUNDLE` is set it replaces the default
  client's trusted roots with that bundle.

## Coverage

- `coverage/terraform/results-ibm.json`: one fixture per resource type, each with
  `verifies(L1)` markers.

## Note, 2026-12-28

IBM withdrew the Cloud Functions service, so the owner replaced `ibm_function_namespace` in
`coverage/terraform/top50.toml` with `ibm_code_engine_function`, which has a fixture.
