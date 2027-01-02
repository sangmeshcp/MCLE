# Verified Permissions

The `verifiedpermissions` service keeps policy stores, Cedar schemas, static and template-linked
policies and templates, and answers `IsAuthorized` and `BatchIsAuthorized`.

## The Cedar subset

MCLE evaluates Cedar itself, for a subset. A policy outside it is refused when it is saved, and a
value outside it when a request sends one, so a decision is never approximated.

Supported:

- `permit` and `forbid`, annotations, `when` and `unless`.
- Scopes with `==`, `in`, `is`, `is ... in`, action lists, and the `?principal` and `?resource`
  template slots.
- Booleans, longs, strings, entities, sets and records.
- `&&`, `||`, `!`, `if then else`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `+`, `-`, `*`, `in`, `has`,
  `like`, `is`, attribute access, `contains`, `containsAll`, `containsAny` and `isEmpty`.

Refused: extension types and functions (`ip`, `decimal`, `datetime`, `duration`), entity tags,
and expressions nested more than 48 deep.

Evaluation follows Cedar: nothing is allowed unless a `permit` applies, any `forbid` that applies
wins, and a policy whose evaluation errors takes no part and is listed in `errors`.

## Validation

`STRICT` needs a schema, and checks only that the entity types and actions a policy's scope names
are in it. Conditions are not type checked, so MCLE can accept a policy that AWS would reject.
Action groups come from the schema.

## Not supported

Identity sources and the `...WithToken` operations, policy store aliases, and KMS encryption.
