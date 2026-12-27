# Permissions per operation

`--iam enforce` judges every operation. Most need one permission: the manifest's `iam_action` on
its `resource`. An operation that needs more declares them all in `permissions` (RFC 0018), and
each is judged on its own. The first refusal is the answer.

```toml
[ops.CreateFunction]
resource = "template:{FunctionName}"
permissions = [
  { action = "lambda:CreateFunction" },
  { action = "iam:PassRole", resource = "{Role}", check = "if-sent", context = { "iam:PassedToService" = "lambda.amazonaws.com" } },
]
```

A non-empty list replaces the default check, so the operation's own permission is listed too.
`iam_action` and `resource` still name the operation in the request log, coverage and fault rules.

| Key | Meaning |
|---|---|
| `action` | The IAM action, `service:Action`, or for Google Cloud `service.resource.verb`. |
| `resource` | A template over the request. Omitted: the operation's own `resource` (which then has to be declared, as `scope`, `template:`, `path:`, `body:` or `query:`). Empty: no resource. |
| `check` | `always` (default): a value the request lacks is `*`. `if-sent`: only when the request sends every value named. `deny-only`: as `if-sent`, and only an explicit deny refuses. |
| `context` | Condition keys added to this check. A value `{Name}` is read from the request, as in a template; the key is left out when the request has no value. A key starting `mcle:secret:` reaches the evaluator only and is never kept or explained. |

## AWS role trust policies and MFA

`sts:AssumeRole` is judged against the role's trust policy, which has to allow the caller, also in
the role's own account. A trust policy that names the caller's account leaves the decision to the
caller's own policies as well; one that names a user or role of that account by ARN is enough by
itself. Root and unsigned requests are not held to it, and a role MCLE does not hold has none.
`GetSessionToken` with an access key needs no permission.

| Request made with | `aws:MultiFactorAuthPresent` | `aws:MultiFactorAuthAge` |
|---|---|---|
| Access key | absent | absent |
| `GetSessionToken` with a code | `true` | seconds since the code was accepted |
| Any other temporary credentials | `false` | absent |
| The `AssumeRole` call itself, with a valid code | `true` | `0` |

Credentials from `AssumeRole` carry no MFA information, so require MFA in the trust policy. To
require it in a permissions policy, use `GetSessionToken`. Because access keys have neither key, a
`Deny` with `Bool` does not apply to them; use `BoolIfExists`. The `Bool`, `Null` and `Numeric*`
operators work, with `IfExists`.

## Templates

`{Name}` is a path parameter, or else the query or body member. `{region}`, `{account}`,
`{project}`, `{subscription}` and `{host}` come from the request. `{copy-source}` is the
`x-amz-copy-source` header, percent-decoded, without the leading `/` and the `?versionId`.

| Path | Yields |
|---|---|
| `{a.b}` | member `b` of `a` |
| `{a[].b}` | one check for each element of the list `a` |
| `{a{}}` | one check for each key of the object `a` |
| `{a{}.b}` | member `b` of each value of `a`; also each member of a tagged union |

A segment after a map is one of its keys (`{Attributes.RoleArn}`).

Two placeholders under the same list are paired element by element. Names are the ones on the
wire; `cargo xtask ci` resolves each path against the vendored spec and refuses one that does not
exist, a template that reads two different lists, and paths into anything but a Smithy spec.
Lists in XML bodies cannot be read.

## What cannot be read

A value of the wrong shape is judged as `*`: only a policy that covers every such resource allows
it, and every deny it could be applies. So is a structure sent as `name.member.1.x` in a query
string. A request that names more than 200 different resources is refused. A gRPC stream is held
to the checks its first message passed.

`/_mcle/iam/explain` gives the refused check (or the first) with the others under `also`.
