# 0010 — AWS IAM control plane and policy evaluation (DESIGN.md §9.2–9.3)

Date: 2026-12-02 · Status: accepted

## Decision

- `aws/iam` (L2): roles, users and customer managed policies through the generic CRUD engine
  (account-wide, `global` hint); attachments, inline policies, `GetPolicyVersion` and access
  keys in the facade. Policy documents are stored but only returned where IAM returns them
  (URL-encoded, as IAM does).
- Access keys from `CreateAccessKey` resolve to their IAM user, like STS session keys resolve
  to assumed roles.
- `mcle_cloud_aws::authz::AwsEvaluator` evaluates the caller's identity-based policies:
  attached customer policies, the built-in `AdministratorAccess`, `ReadOnlyAccess` and
  `PowerUserAccess` (approximations), and inline policies. Explicit deny, then allow, else
  implicit deny; wildcards, `NotAction`/`NotResource`, string/ARN/bool/null operators with
  `IfExists`; context keys `aws:PrincipalArn`, `aws:PrincipalAccount`, `aws:RequestedRegion`,
  `aws:username`.
- Root credentials (including the default `test` keys) are unrestricted by identity policy, so
  existing setups see no change in any mode; resource-policy denies apply to them (0025). Roles assumed
  through STS but never created in IAM evaluate as denied.
- Each cloud crate exports `evaluators(host)`; `mcle-bundle` registers them. The gateway passes
  `mcle:sandbox` and `mcle:service` in `AuthzRequest.context`.

## Not yet

Permission boundaries, SCPs, session policies, and policy versions beyond `v1`. Resource
policies are covered in [0025](0025-iam-enforce.md). Resources are matched as ARNs only where a manifest
declares an ARN template; otherwise the request's name matches the final ARN segment.
