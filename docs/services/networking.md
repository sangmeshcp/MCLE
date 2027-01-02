# DNS and load balancers

Names, HTTP endpoints and APIs that cloud resources get are served locally.

## DNS

`mcle start` serves DNS on port 5353 over UDP and TCP (a free port under `mcle run` and
`mcle tf`; `ports.dns` in `/_mcle/info`, `MCLE_DNS` under `mcle run` and `mcle exec`). It answers
authoritatively for every zone created through Route 53, Azure DNS and Private DNS, Cloud DNS,
OCI DNS, IBM DNS Services and IBM Cloud Internet Services, public and private alike, and resolves `*.localhost` to
`127.0.0.1` and `::1`. Names outside those zones get `REFUSED`: the server does not recurse, so
point only the test domains at it.

```sh
dig @127.0.0.1 -p 5353 www.example.com
```

A, AAAA, CNAME (followed within the zones), NS, SOA, MX, TXT, SRV, PTR and CAA records are
served, with wildcard names, `NXDOMAIN` with the zone's SOA, and truncation over UDP. Route 53
alias records are served as CNAMEs to their target. Changes are visible as soon as the API call
returns. The server answers from the default sandbox. See
[0040](../decisions/0040-dns-server.md).

IBM Cloud Internet Services (CIS) serves zones (domains) and their DNS records on
`api.cis.cloud.ibm.com`, tested with IBM's Python SDK and the Terraform provider. A zone stays
`pending`, as nothing checks its delegation, and `proxied` records answer with their own content.
No other CIS feature is emulated.

## Load balancers and function URLs

Requests whose `Host` is an Application Load Balancer's `DNSName` or a Lambda function URL's
host are served as that endpoint, so the application's own paths never reach an AWS API:

```sh
curl -H "Host: web-abc123.us-east-1.elb.amazonaws.com" http://127.0.0.1:4700/api/items
curl -H "Host: <url-id>.lambda-url.us-east-1.on.aws" http://127.0.0.1:4700/
```

Listener rules (path, host, method, header and query conditions) choose between
`fixed-response`, `redirect` and `forward` actions. Forwarding to a `lambda` target group
invokes the function with the ALB event; function URLs use payload format 2.0. Other target
types answer 502, and `AWS_IAM` auth on function URLs is not enforced. See
[0041](../decisions/0041-http-endpoints.md).

## CloudFront (AWS)

A `Host` that is a distribution's domain name, its `<id>.cloudfront.localhost` form or one of
its aliases is served by the distribution. See [CloudFront and edge code](cloudfront.md).

## Classic Load Balancers (AWS)

The classic `elb` API is served as a control plane: load balancers, listeners, subnets, zones,
security groups, instances, health check settings, policies, attributes and tags. **No traffic
is forwarded** and no health check is sent: a registered instance is `InService` while it is
running.

## API Gateway (AWS)

HTTP APIs and WebSocket APIs (`apigatewayv2`) and REST APIs (`apigateway`) are served on their invoke URL. Send the API's host name in `Host`,
or use `<api-id>.execute-api.localhost`, which `curl` and browsers resolve to loopback (not
every C library does):

```sh
curl http://<api-id>.execute-api.localhost:4700/items
curl -H "Host: <api-id>.execute-api.us-east-1.amazonaws.com" http://127.0.0.1:4700/items
```

`ApiEndpoint` is the `.localhost` form while MCLE's public host is loopback, and
`<public-url>/_aws-exec/<api-id>.execute-api.<region>.amazonaws.com` otherwise.

### HTTP APIs

| Supported | Behaviour |
|---|---|
| Routes | Exact paths beat `{name}`, which beats `{proxy+}`; a named method beats `ANY`; `$default` catches the rest. |
| Stages | `$default` at the root, others under `/<stage>`. A stage serves its deployment's snapshot, or the live configuration with auto-deploy. Stage variables work in integration URIs. |
| Integrations | `AWS_PROXY` to Lambda (payload 1.0 and 2.0) and `HTTP_PROXY`. |
| CORS | Preflight and response headers from the API's configuration. |
| Authorizers | JWT (RS256, ES256; issuer, audience, expiry, scopes) and Lambda `REQUEST` (payload 1.0 and 2.0, simple or IAM policy responses). |

### REST APIs

A REST API is invoked under its stage, as in `/prod/items`, and serves the snapshot taken by
the stage's deployment.

| Supported | Behaviour |
|---|---|
| Resources | `{name}` and `{proxy+}` path parts, with `ANY` methods. |
| Integrations | `AWS_PROXY` to Lambda, `HTTP_PROXY` (request parameter mappings and literals) and `MOCK`. |
| Templates | Literal text only, without `$` or `#`: enough for the usual `MOCK` CORS preflight. |
| Authorizers | Lambda `TOKEN` and `REQUEST`, answering with an IAM policy. |
| API keys | `apiKeyRequired` methods accept an enabled key from a usage plan that lists the stage. `GetUsage` counts the requests; `ImportApiKeys` reads CSV. |
| OpenAPI | `ImportRestApi`, `PutRestApi` (`merge` or `overwrite`) and `GetExport` for OpenAPI 2.0 and 3.x; import takes JSON or YAML, export writes JSON. Extensions MCLE would not apply are refused. |
| Gateway responses | Status, static headers and `application/json` templates with `$context.error.*`, applied from the deployed snapshot to refusals and integration failures. |
| Test invoke | `TestInvokeMethod` runs the method as configured now, skipping authorization and API keys. The log is a summary, not AWS's execution log. |
| Documentation, certificates | Documentation parts and versions, and self-signed client certificates, are stored; certificates are not presented to backends. |

Also rejected on REST APIs: private endpoints, `AWS` and `HTTP` non-proxy integrations,
`AWS_IAM` and Cognito authorization, usage plan quotas and throttling, stage caching,
canaries and tracing.

### WebSocket APIs

`ApiEndpoint` is a `ws://` URL; connect to `<ApiEndpoint>/<stage>`, or with `wss://` on the same
port. A stage serves its deployment's snapshot.

| Supported | Behaviour |
|---|---|
| Routes | `$connect`, `$disconnect`, `$default` and custom routes chosen by the route selection expression (`$request.body.<property>`, or text with `${request.body.<property>}` parts). A message no route takes is answered `Forbidden`. |
| Route responses | A route with a `$default` route response sends the integration's response body back. |
| Integrations | `AWS_PROXY` to Lambda (with the connection id in `requestContext`), `HTTP_PROXY` and `MOCK`. |
| `$connect` | `AWS_IAM` or a Lambda `REQUEST` authorizer. A refusal answers the client with the authorizer's or integration's HTTP status. |
| Management API | `apigatewaymanagementapi`: PostToConnection, GetConnection and DeleteConnection; `GoneException` once a connection is closed. |
| Limits | 32 KB a frame, 128 KB a message, closed after 10 minutes idle or 2 hours, 1024 connections for the emulator. Idle time and lifetime follow the emulator's clock. |

The management endpoint is `<endpoint>/_aws-exec/<api-id>.execute-api.<region>.amazonaws.com/<stage>`,
which needs no DNS (inside a function, `<endpoint>` is `AWS_ENDPOINT_URL`):

```python
api = boto3.client("apigatewaymanagementapi",
                   endpoint_url=f"http://127.0.0.1:4700/_aws-exec/{api_id}.execute-api.us-east-1.amazonaws.com/prod")
api.post_to_connection(ConnectionId=connection_id, Data=b"hello")
```

With `--iam enforce`, `AWS_IAM` routes need `execute-api:Invoke` on
`arn:aws:execute-api:<region>:<account>:<api-id>/<stage>/$connect`, and the management API needs
`execute-api:ManageConnections` on `.../<api-id>/<stage>/<METHOD>/@connections/<id>`. Each route's
function needs the Lambda permission for `.../<api-id>/<stage>/<routeKey>`; without it the client is
sent `Internal server error`, and `$disconnect` does not run. A reset
closes the sandbox's connections, and connections do not survive a restart. Gaps are listed in
[Known gaps](../known-gaps.md).

### Limits

- **No egress.** HTTP proxy integrations reach only loopback addresses, `localhost` names and
  MCLE's own endpoints (`https` only to MCLE). Redirects are returned, not followed. Other
  names are never resolved.
- **JWT keys** are discovered only from loopback or MCLE issuers. Other issuers, such as a
  real identity provider, need their JWKS listed in `MCLE_OIDC_JWKS`.
- **Lambda permission.** With `--iam enforce`, a function needs a resource policy that lets
  `apigateway.amazonaws.com` invoke it from the API's `execute-api` ARN, else requests get 500.
  Invocations are not otherwise authorized; `AWS_IAM` route authorization is rejected.
- Authorizer results are not cached.
- Rejected with an error on HTTP APIs: VPC links, TLS settings, parameter mappings, mapping
  templates, AWS service integrations, API keys, route throttling and access logs.
- HTTP APIs import and export OpenAPI 3.0 (`ImportApi`, `ReimportApi`, `ExportApi`). Custom domain
  names, API mappings, routing rules and VPC links are records only; models are not implemented.
- Requests that carry neither a sandbox header nor a sandbox key use the default sandbox.

## Azure Load Balancer

The control plane behaves; **no traffic is forwarded** and no probe is sent.

- Frontends, backend pools, probes, rules, outbound and inbound NAT rules are the same items
  seen inside the load balancer and as child resources.
- A reference to a child, public IP address or subnet that does not exist is refused, so a
  child that is still referred to cannot be removed.
- Public IP addresses name the frontend using them and cannot be deleted meanwhile. Pools and
  NAT rules list the network interfaces that joined them; removing the child removes the
  membership.
- Two rules on one frontend cannot share a port and protocol. Entity tags change on every
  write, and a stale `If-Match` is answered with 412.

Not implemented: rule health, port mapping queries, IP-based migration and swapping public IPs.


## Azure Application Gateway

Application gateways and web application firewall policies are managed through the network
API. A gateway's listeners, ports, pools, settings and rules get child ids, and a reference
to a child, subnet or public IP address that does not exist is refused. `start` and `stop`
change `operationalState`. No traffic is routed and backend health is not served. See
[0090](../decisions/0090-azure-google-catalogue.md).

## AWS Cloud Map

- HTTP, private DNS and public DNS namespaces, services, instances, tags and operations, which
  have finished by the time their request returns.
- A DNS namespace has a Route 53 hosted zone. Registering, deregistering and marking an instance
  unhealthy changes its A, AAAA, CNAME and SRV records, which the DNS server answers for the
  default sandbox. The caller needs the Route 53 permissions, as on AWS.
- `DiscoverInstances` filters by query and optional parameters and by health. SDKs add a `data-`
  host prefix to it: with a local endpoint, turn the prefix off (`inject_host_prefix=False` in
  boto3).
- Custom health status is honoured. No health checks are run; `AWS_ALIAS_DNS_NAME` and
  `AWS_EC2_INSTANCE_ID` are rejected.

## Route 53 Resolver and DNS Firewall

Inbound and outbound endpoints (addresses are taken from the subnets in EC2), forwarding and
system rules and their VPC associations, query logging configurations, firewall domain lists,
rule groups and rules, per-VPC firewall and DNSSEC settings, and tags. These are configuration
only: no query is forwarded, logged, blocked or validated. VPCs and security groups are not
checked to exist.

## Service Directory (Google Cloud)

Namespaces, services and endpoints, with IAM policies on namespaces and services and
`services.resolve`. Deleting a namespace or service deletes what is under it. Resolve and list
filters are `field=value` and `field:value` terms joined by `AND`. A Cloud DNS zone cannot be
backed by a namespace.
