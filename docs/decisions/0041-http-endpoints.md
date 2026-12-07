# 0041: Load balancer and function URL endpoints

## Context

Applications behind an Application Load Balancer or a Lambda function URL are called with
plain HTTP on a hostname the cloud assigns (`<name>-<id>.<region>.elb.amazonaws.com`,
`<id>.lambda-url.<region>.on.aws`). The path is the application's own, so it can clash with any
AWS REST route, and these requests are unsigned (or signed for `lambda`, with `AWS_IAM` auth).

## Decision

- The AWS adapter recognises those hosts (and the same names under `.localhost`) and moves the
  host into a `/_aws-http/{Host}` path prefix before routing, with a routing hint, so the
  request reaches only the `httpendpoints` service.
- `httpendpoints` reads the ELBv2 records from the crud engine: the load balancer by
  `DNSName`, its lowest-port listener, the listener's rules in priority order (path, host,
  method, header and query conditions with `*` and `?`), then the default actions.
  `fixed-response`, `redirect` and `forward` actions are supported; `authenticate-*` actions
  are skipped.
- Forwarding to a `lambda` target group builds the ALB Lambda event and maps the proxy
  response back to HTTP. Lambda errors and malformed responses are 502, empty target groups
  503. Instance and IP targets are not proxied (502).
- Function URLs build the payload format 2.0 event and accept either a proxy response or any
  JSON value (returned as a 200 JSON body), as Lambda does.
- Functions are reached through a target registry in the functions runtime
  (`register_target`/`invoke_target`), which Lambda fills, so `httpendpoints` does not depend
  on the Lambda service.
- ELBv2 gains rules and target registration. Targets live on the target group record and
  always report `healthy`.

## Consequences

- `AuthType: AWS_IAM` on a function URL is stored but not enforced, and CORS settings are not
  applied to responses.
- Multi-value headers on ALB target groups are not modelled; repeated request headers are
  joined with commas.
- A test calls the endpoint at MCLE's address with the assigned name in the `Host` header, or
  resolves the name to MCLE.
