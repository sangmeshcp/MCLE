# 0015 — AWS rpcv2 CBOR protocol

Date: 2026-12-03 · Status: accepted

## Context

CloudWatch's Smithy model lists `rpcv2Cbor`, `awsJson1_0` and `awsQuery`. The Go SDK (and so
the Terraform AWS provider) sends `rpcv2Cbor`: `POST /service/<ServiceShape>/operation/<Op>`
with `smithy-protocol: rpc-v2-cbor`. Its decoder needs timestamps as CBOR tag 1 and
floating-point members as CBOR floats, which a JSON value cannot express.

## Decision

- `rpcv2Cbor` is first in the codegen protocol table (SDK preference order); its ops route by
  path.
- `mcle_cloud_aws::cbor` is an in-house RFC 8949 codec (no new dependency). Requests decode to
  the JSON forms the JSON protocols use: byte strings as base64 strings and tag-1 timestamps as
  epoch seconds.
- Codegen derives `cbor.time.<member>` and `cbor.float.<member>` hints from the model's output
  shapes. The shaper encodes responses with them; errors are `{__type, message}` with
  `x-amzn-query-error` for query-compatible clients.
- `aws/cloudwatch` metric alarms are generic CRUD with a facade for `DescribeAlarms` filtering
  and the batch `DeleteAlarms`.

## Not yet

A service answers one protocol. Clients that send CloudWatch `awsJson1_0` (`X-Amz-Target`, e.g.
botocore 1.44) or `awsQuery` get 501. Serving several protocols per service needs the request's
protocol at render time, which is a change to the `RequestContext` API and so an RFC.
