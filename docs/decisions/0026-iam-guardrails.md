# 0026 — IAM guardrails and conditions on every cloud (DESIGN.md §9.3)

Date: 2026-12-05 · Status: accepted

These features limit what a grant allows. Each one is evaluated before or alongside the grants
described in decisions 0010 to 0014.

## Decision

### AWS

- **Organizations** (new `organizations` service, L2). The organization, its root, OUs,
  accounts, policies and attachments are stored as one document per sandbox.
  - Enabling `SERVICE_CONTROL_POLICY` attaches `FullAWSAccess` to the root.
  - `CreateAccount` also creates `OrganizationAccountAccessRole` in the new account.
- **Service control policies.** For a caller in a member account, every level from the root
  down to the account must allow the action, and an explicit deny at any level wins. The
  management account and accounts outside the organization are exempt.
- **Permissions boundaries.** `Put/DeleteRolePermissionsBoundary` and
  `Put/DeleteUserPermissionsBoundary` are supported, and `PermissionsBoundary` can be set on
  `CreateRole` and `CreateUser`. A boundary limits identity-policy allows. It does not limit
  resource-policy allows for the same account.
- **Session policies.** `AssumeRole` stores `Policy`, `PolicyArns` and session `Tags`.
  - Session policies limit the session the same way a boundary does.
  - Session tags become `aws:PrincipalTag/*`.
- **Order of evaluation.** SCPs come first. Then come the identity decision, the session
  policy and boundary limits, and resource policies. The denial reason names the layer:
  `… because no service control policy allows the X action`, or `… with an explicit deny in
  a permissions boundary`.

### Azure

- **Deny assignments.** The six vendored `DenyAssignments_*` GET and list operations are
  supported.
  - Azure creates deny assignments only through deployment stacks, blueprints and managed
    applications, none of which MCLE emulates. So MCLE adds `PUT` and `DELETE` at the same
    path through an MCLE-authored excerpt spec (`authorization-denyassignments-write.json`),
    for tests to use.
  - Deny assignments are checked before role assignments, and they apply even when the sandbox
    has no role assignments.
  - Supported fields: `principals` (the all-zeros ID means everyone), `excludePrincipals`,
    `doNotApplyToChildScopes`, the permission lists, and `condition`.
  - Denied calls fail with `DenyAssignmentAuthorizationFailed`.
- **ABAC conditions** (`conditionVersion` 2.0) on role and deny assignments.
  - Syntax: `AND`/`&&`, `OR`/`||`, `NOT`/`!`, `ActionMatches`, and the String*, DateTime* and
    Bool* operators, with single values or `{…}` sets.
  - Attributes: `@Resource`/`@Request` attributes that name a segment of the resource ID
    (`…/containers:name`, `…/blobs:path`, `storageAccounts:name`), and
    `@Environment[UtcNow]`.
  - Blob tags, custom security attributes and `SubOperationMatches` make their comparison
    false.
- **Blob data actions.** Blob and container operations report
  `template:{host}/{containerName}/{blob}`, and the gateway now fills `{host}` from the Host
  header. The evaluator maps that to the storage account's ARM ID, so conditions can see the
  container and blob.
  - Requests authorized with Shared Key or SAS bypass RBAC, as in Azure.
  - Data-plane denials fail as storage does, with XML `AuthorizationPermissionMismatch`.

### Google Cloud

- **IAM conditions.** Binding conditions are evaluated with a CEL subset:
  - `resource.name`, `resource.type` and `resource.service`.
  - `request.time` and `timestamp()`.
  - `startsWith`, `endsWith` and `contains`.
  - The `get*` timestamp accessors, comparisons, `in`, `&&`, `||` and `!`.
  - `matches()` and other functions make the expression false.
- **Policy versions.**
  - `setIamPolicy` rejects a policy that has conditional bindings unless it is version 3.
  - `getIamPolicy` below version 3 returns conditional bindings as `{role}_withcond_{hash}`
    with the condition removed, as Google Cloud does.
- **Deny policies** (new `iamv2` service with the vendored `iam/v2` discovery document, L2).
  - Supported calls: `createPolicy`, `get`, `listPolicies` (without rules), `update` and
    `delete`, which return finished operations, and `operations.get`.
  - Deny policies attached to a project apply to every resource in it, before allow policies.
    They apply even when no allow policies exist.
  - Principals: `principal://goog/subject/…`,
    `principal://iam.googleapis.com/projects/-/serviceAccounts/…` and
    `principalSet://goog/public:all`.
  - Permissions use the `service.googleapis.com/resource.verb` form, with wildcards and
    exceptions.
  - `denialCondition` uses the same CEL subset as binding conditions.

### OCI

- **Dynamic-group matching rules** are evaluated against the caller's instance or resource
  principal.
  - Syntax: `ANY {…}`, `ALL {…}`, `=` and `!=`.
  - Variables: `instance.id`, `instance.compartment.id`, `resource.id`, `resource.type`,
    `resource.compartment.id` and `tag.<ns>.<key>.value`.
  - Compartments come from the security token's claims. Tags come from the instance's
    stored record.
- **Policy `where` clauses** are evaluated with the same grammar, plus `/pattern*/` values.
  - Request variables: `request.permission`, `request.principal.id`,
    `request.principal.type`, `request.user.id`, `request.groups.id` and `request.region`
    (as a key such as `iad`, or a name).
  - Target variables: `target.compartment.id`, `target.compartment.name` and
    `target.bucket.name`.
  - Tag variables: `target.resource.tag.<ns>.<key>`,
    `target.resource.compartment.tag.<ns>.<key>` and
    `request.principal.group.tag.<ns>.<key>`, read from defined tags.
  - A variable that doesn't apply to the request makes its condition false, as in OCI.

### IBM Cloud

- **Context-based restrictions** (new `cbr` service, MCLE-authored excerpt, L2).
  - Supported calls: zones, rules and account settings, with ETags and `If-Match`.
  - An `enabled` rule whose resource attributes match the request allows it only from an IP in
    one of its contexts' network zones, after excluded addresses are removed.
  - `ipAddress`, `ipRange` and `subnet` addresses match. `vpc` and `serviceRef` addresses never
    match.
  - Rules in `report` mode never deny.
  - CBR is checked before access policies, and it applies even when no access policies exist.
- **Source IP.** The gateway now adds `mcle:source-ip` to every authorization request. It is
  the first `X-Forwarded-For` hop, or else the TCP peer, so tests can act as a caller from any
  network.

## Core changes

There are two small changes outside the cloud crates. Neither adds a cloud dependency or
changes the SDK API:

- The gateway's resource templates accept `{host}`.
- The authorization context carries `mcle:source-ip`.

## [VERIFY]

- The message and code Google Cloud returns for `setIamPolicy` with conditions below version 3.
- The exact text of Azure's `DenyAssignmentAuthorizationFailed` message.
- IBM's CBR IAM action names (`context-based-restrictions.zone.*`, `….policy.*`). The 412 that
  `replace_zone`/`replace_rule` return for a stale `If-Match`.
- OCI `request.region` accepts both region keys and names here. OCI documents keys.

## Not yet

- S3 ACLs and access points, KMS grants and Lambda resource policies.
- `aws:SourceIp` and other network condition keys on AWS.
- Blob index tags in Azure conditions.
- GCP deny policies on folders and organizations, and resource tags in GCP conditions.
- OCI `request.operation` and `request.utc-timestamp`.
- CBR `endpointType`, `mfa` and `vpc` contexts. A context naming an attribute MCLE cannot judge
  admits nothing, so the restriction stays in force.
