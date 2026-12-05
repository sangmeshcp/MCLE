# 0025 — IAM enforce mode: native errors and AWS resource policies (DESIGN.md §9.3)

Date: 2026-12-05 · Status: accepted

## Decision

- **Native errors.** On a deny, the gateway attaches `details.iamDenied` (principal, action,
  resource, reason, request ID) to the generic access-denied error. Each cloud adapter turns it
  into that cloud's error in `render_error`, so the SDK API and engine traits are unchanged:
  - AWS: `User: <arn> is not authorized to perform: <action> on resource: <arn> because no
    identity-based policy allows the <action> action`, or `… with an explicit deny in an
    identity-based|a resource-based policy`. The code is `AccessDenied` for awsQuery, restXml
    and ec2Query, and `AccessDeniedException` for JSON. SQS and CloudWatch, which are
    query-compatible, also send `AccessDenied` in `x-amzn-query-error`. Names and URLs are shown
    as ARNs.
  - Azure: `AuthorizationFailed`, with ARM's message naming the client, the action (expanded
    for generic resource operations) and the scope.
  - Google Cloud: 403 `PERMISSION_DENIED`, `Permission '<p>' denied on resource '<r>' (or it
    may not exist).`, plus a `google.rpc.ErrorInfo` detail with reason `IAM_PERMISSION_DENIED`.
  - OCI: 404 `NotAuthorizedOrNotFound`, `Authorization failed or requested resource not found.`
  - IBM: 403 `forbidden`, `You are not authorized to perform this action.`; COS uses
    `AccessDenied`.
- **AWS resource policies.** The evaluator resolves the request's resource for S3 (bucket
  policy), SQS and SNS (`Attributes.Policy`), KMS (key policy; an alias resolves to its key)
  and Secrets Manager (`ResourcePolicy`) from their stored CRUD records, matched by ARN.
  - An explicit deny in either the identity policies or the resource policy wins.
  - Same account: either policy can allow.
  - Cross account (the resource's account differs from the caller's): both must allow.
  - Root is allowed by its identity, but resource-policy denies still apply to it.
  - Principals: `*`, `{"AWS": …}` with the caller's role or user ARN, or the account (an ID or
    `:root`). As in AWS, an account principal delegates to identity policies for the account's
    users and roles, but an account principal in a Deny applies to all of them. `NotPrincipal`
    is supported, and `Service` principals never match a caller.
  - The KMS default key policy (`Id: key-default-1`) only delegates to IAM.
  - New context keys: `aws:ResourceAccount`, `aws:ResourceTag/<k>` and `aws:PrincipalTag/<k>`.
- **Resources.** S3 object operations report `{Bucket}/{Key}`; SQS message operations,
  SNS `Publish`/`PublishBatch` and KMS key operations report their queue, topic or key, so
  resource ARNs in policies match.
- **CLI.** `mcle iam explain --request-id <id>` prints the decision record, and `mcle iam mode
  <off|audit|enforce>` switches the mode of a running instance.

## [VERIFY]

- IBM's error code and message for a denied platform API call vary between services. The
  form above follows the Resource Controller.
- `aws:SourceArn` and `aws:SourceAccount` are only present on service-to-service calls.
  MCLE's internal deliveries (for example SNS to SQS) do not go through the gateway, so these
  keys are never set.

## Not yet

Permission boundaries, SCPs, session policies, S3 ACLs and access points, KMS grants, Lambda
resource policies, Azure deny assignments and ABAC conditions, GCP IAM conditions and deny
policies, OCI tag conditions, and IBM context-based restrictions.
