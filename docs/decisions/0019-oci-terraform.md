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
- **Upstream breakage.**
  - The `terraform-oci-vcn` v4.0.0 examples do not pass the module's required `tenancy_id`, so
    that repo is pinned at v3.6.0, where examples and module agree.
  - Some tdf modules reference `terraform-oci-tdf-network` and `-subnet` at `v0.9.3`, a tag
    that no longer exists. Those sources are left unpinned and their cases are not run.
  - Most `terraform-oci-tdf-iam*` examples pass values that Terraform 1.x rejects for the
    module's variable types. `terraform-oci-iam`'s example requires Terraform 0.12. The drg
    `rpc` example uses provider aliases it never defines. These are recorded as skipped.

## Coverage

- `coverage/terraform/results-oci.json`: one fixture per resource type, each with
  `verifies(L1)` markers.
- `coverage/terraform/modules-oci.json`: module examples, with the commit of every module each
  one used.
