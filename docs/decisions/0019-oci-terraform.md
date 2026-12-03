# 0019 — Running the oracle/oci provider and its published modules against MCLE

Date: 2026-12-03 · Status: accepted

## Decision

- **Endpoints and signing.** The provider keeps its public `*.oraclecloud.com` endpoints and
  the harness's CONNECT proxy (0017) tunnels them to the emulator. The provider block names a
  throwaway RSA key that the harness generates. MCLE parses the HTTP signature but does not
  check it (0005), so any key works.
- **Spec excerpts.** Oracle's API specs carry no open-source licence (0003), so each OCI service
  is described by an MCLE-authored excerpt in `specs/oci/api/<service>.json`. An excerpt has
  operation ids, paths and `x-mcle-iam-action` permission names taken from the OCI API
  reference and SDK. `specs.lock` marks these files `status = "excerpt"`.
- **OCID resources.** Most OCI APIs share one shape: `CreateX` returns the resource with a new
  OCID, `Get`/`Update`/`Delete` take it as a path parameter, `ListXs` filters by compartment,
  and every resource has a `lifecycleState`. `mcle_cloud_oci::ocid` serves that shape from the
  shared CRUD store under `oci.<ocid type>`. Services add per-kind defaults and their own
  actions.
- **Work requests.** Many OCI services answer a create, update or delete with an
  `opc-work-request-id`, and the provider polls that work request and then reads the resource id
  from its `resources`. Every standard operation served by `ocid` records a finished
  (`SUCCEEDED`) work request and returns its id. A service that has a work-request API serves
  it from those records.
  - The shared Work Requests API (`/20160918/workRequests`, used by Database among others)
    serves the same records.
  - Load Balancing has its own work-request model: `loadBalancerWorkRequests` with a
    `lifecycleState` and the `loadBalancerId`. A create returns only the work request, and
    backend sets, backends and listeners are named parts of the load balancer's record, as
    the API returns them.
- **Deleted resources.** Some resources stay readable after deletion, in a final state that the
  provider polls for (`DELETED` for Functions, OKE, API Gateway and MySQL; `TERMINATED` for
  Autonomous Database). Such a kind keeps its record in that state and leaves it out of lists
  and of name and child checks.
- **Key Management endpoints.** Each vault has its own management and crypto hosts, and key
  operations go to the vault's management host. MCLE names the vault in that host and finds it
  from the request's `Host` header.
- **Functions.** The provider sleeps five minutes after destroying an application, against any
  endpoint ("known service issue"), so those fixtures are slow but pass within the default step
  timeout.
- **Child resources.** A child names its parent in the body or the path. Creating one under a
  missing parent is a 404, and deleting a parent that still has children is a 409, as in OCI.
- **Core networking.**
  - A new VCN gets its default route table, security list and DHCP options.
  - A VCN cannot be deleted while anything other than those defaults is in it, and a DRG
    cannot be deleted while attachments or remote peerings reference it (409, as in OCI).
  - NSG rules are kept on the group's record and served only through the rule actions.
- **Deleted tag definitions.** After a tag or tag namespace is deleted, the provider polls it
  until it reads `DELETED`. MCLE keeps deleted tags and namespaces readable in that state, and
  leaves them out of lists and of name-uniqueness checks.
- **Published modules.** `tests/terraform/modules.py` runs the examples of the
  [oracle-terraform-modules](https://github.com/oracle-terraform-modules) repos unchanged.
  - Each case is a `.tfvars` file naming one example. The example runs inside a copy of its
    repo, so relative sources such as `../../` resolve.
  - Module sources on GitHub or the registry are rewritten to local checkouts of the commits
    in `tests/terraform/oci/modules/modules.lock`. A source with `?ref=` gets its own pin, so
    a run never follows a branch.
  - Credentials also go in the `OCI_*` environment variables, for modules that declare a
    provider block of their own without them.
  - Modules written before Terraform 0.13 name no provider source, so Terraform looks for
    `hashicorp/oci`. The public registry serves `oracle/oci` releases under that name, so a
    local mirror needs a copy there too.
  - A case whose second line is `# skip: <reason>` is recorded without being run. It is for
    examples that fail before any API call, against any endpoint.
  - Results go to `coverage/terraform/modules-oci.json`.
- **Parallel changes to one record.** Terraform creates sibling resources in parallel, such
  as several rules on one security group or several parts of one load balancer. Each request
  reads, changes and writes back the parent record, so `Ocids::modify` holds a lock across the
  read and the write; without it, one of the changes is lost.
- **Output-only plans.** The provider stores an empty set as null on create and as `[]` on
  refresh, which changes an output but no resource. The harness reads the saved plan and
  passes a plan whose resource changes are all no-ops.
- **Upstream breakage.**
  - The `terraform-oci-vcn` v4.0.0 examples do not pass the module's required `tenancy_id`, so
    that repo is pinned at v3.6.0, where examples and module agree.
  - Some tdf modules reference `terraform-oci-tdf-network` and `-subnet` at `v0.9.3`, a tag
    that no longer exists. Those sources are left unpinned and their cases are not run.
  - Most `terraform-oci-tdf-iam*` examples pass values that Terraform 1.x rejects for the
    module's variable types. `terraform-oci-iam`'s example requires Terraform 0.12. The drg
    `rpc` example uses provider aliases it never defines. These are recorded as skipped.
  - The `terraform-oci-logging` vcnflow_log example omits the module's required `tenancy_id`;
    the observability alarm example hard-codes a placeholder compartment; the tdf-lb ssl
    example reads certificate files the repo does not include. All three are skipped.

## Coverage

- `coverage/terraform/results-oci.json`: one fixture per resource type, each with
  `verifies(L1)` markers.
- `coverage/terraform/modules-oci.json`: module examples, with the commit of every module each
  one used.
