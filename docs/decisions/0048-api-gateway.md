# 0048 — API Gateway specs and invoke URLs

Date: 2026-12-22 · Status: accepted

## Vendored

`api-gateway`, `apigatewayv2` and `apigatewaymanagementapi` from `aws/api-models-aws`
(Apache-2.0) at `79d181d32e98`, as listed in decision 0047 and approved by the owner. They are
recorded in `specs/specs.lock`, so `spec-sync` tracks them. The management API is only needed
for WebSocket APIs and has no facade yet.

## Invoke URLs

- One facade, `executeapi`, serves every API, because the host names an API id and not its kind.
  The control planes and the facade share state documents described in `mcle_cloud_aws::apigw`.
- Outbound requests (HTTP proxy, JWKS discovery) go only to addresses MCLE chooses itself; no
  host name is resolved (`mcle_cloud_aws::egress`, DESIGN §15.1).
- The Lambda permission check runs in the AWS IAM evaluator, which is what knows whether a
  denial blocks. A denied invocation answers 500, as AWS does.
