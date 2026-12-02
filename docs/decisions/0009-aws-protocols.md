# 0009 — AWS protocol families for generic L1 (DESIGN.md §14.3–14.4)

Date: 2026-12-02 · Status: accepted

## Decision

One generic CRUD shaper (`clouds/aws/src/shaper.rs`) serves all six AWS protocols
(awsJson1_0/1_1, awsQuery, ec2Query, restJson1, restXml). Protocol envelopes live in
`clouds/aws` (`query.rs`, `xml.rs`); service quirks are `[crud.resources.*]` hints in
`service.toml`, optionally scoped to one operation (`"wrap.GetFunction" = "Configuration"`).

Codegen derives the hints that depend on the model, so they are never hand-written:
`xml.ns`, `xml_root.<Op>`, `xml.name.*`, `xml.item.*`, `xml.flat.*`, `xml.map.*` (from
`xmlNamespace`/`xmlName`/`xmlFlattened`/map shapes) and `status.<Op>` (non-200 `http` codes).

Routing between AWS services sharing one endpoint uses the SigV4 signing name (RFC 0001).

## Consequences

- Vendored: SNS (awsQuery), Lambda (restJson1), EC2 (ec2Query), S3 (restXml), pinned with the
  existing models. Each has one resource at L1, verified with boto3 (`tests/sdk/test_aws_protocols.py`).
- Typed shapes are generated only for implemented ops (L1+ or custom); L0 ops use JSON values.
  EC2's generated code went from 2.6 MB to 0.9 MB and its debug build from 84 s to 10 s.
- `x-id=<Op>` query literals in Smithy URIs are not required for routing: botocore omits them.
  Ops that differ only by `x-id` (e.g. `PutObject`/`CopyObject`) tie on score and need header
  disambiguation when they leave L0 (object engine, P2).
- awsQuery map members (`X.entry.N.key/value`) decode to JSON objects.
