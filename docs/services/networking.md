# DNS and load balancers

Names and HTTP endpoints that cloud resources get are served locally.

## DNS

`mcle start` serves DNS on port 5353 over UDP and TCP (a free port under `mcle run` and
`mcle tf`; `ports.dns` in `/_mcle/info`, `MCLE_DNS` from `mcle env`). It answers
authoritatively for every zone created through Route 53, Azure DNS and Private DNS, Cloud DNS,
OCI DNS and IBM DNS Services, public and private alike, and resolves `*.localhost` to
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
