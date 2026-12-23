# RFC 0018: Several permissions per operation

- Status: implemented, option A (accepted 2026-12-23). Choices made and what is still unchecked:
  [docs/decisions/0053](../docs/decisions/0053-declared-permissions.md)
- Author: MCLE maintainers
- Affects: `mcle-sdk` (`OpMeta`, `OpInput`), `mcle-gateway` (authorization), `mcle-iam`
  (explain records), `xtask` (manifests, codegen, lint), `clouds/aws`, AWS service manifests.
  Principle: semantics live in engines; every op declares what it checks.

## Motivation

An operation declares one `iam_action` and one `resource`, and the gateway authorizes once. An
evaluator sees only that resource string, never the parameters or headers. Real requests need more:

| Request | Permissions AWS checks | Today |
|---|---|---|
| `lambda:CreateFunction` | the function, and `iam:PassRole` on `Role` | the manifest writes `passing <service> {Role} for <arn>` |
| `ecs:RunTask`, `ec2:RunInstances`, `events:PutTargets` | `PassRole` on roles nested in the body or in lists | not checked: only top-level parameters can be named |
| `s3:CopyObject` | read the source (`x-amz-copy-source` header), write the target | `s3:GetObject` on `*` |
| `dynamodb:TransactWriteItems` | one action per item, on that item's table | three actions on `*` |
| `dynamodb:BatchGetItem` / `BatchWriteItem` | each table in `RequestItems` | `*` |
| `kms:ReEncrypt` | `ReEncryptFrom` the source key, `ReEncryptTo` the destination | `<source> to <destination>` |

The workaround (`clouds/aws/src/compound.rs`) packs several resources into one string and parses it
back. That string is also what the request log, `/_mcle/iam/explain` and fault rules see, so for
those operations they show `passing …` instead of the resource, and a fault rule naming the
resource does not match. A list cannot be packed at all, and a value holding the separator words
has to be handled defensively.

## Design

Two designs were compared. **A is recommended.**

### A. Declared permissions, extracted by the gateway

A manifest lists what an operation checks; the gateway builds one `AuthzRequest` per permission and
calls the evaluator once for each. The first refusal is the answer. No evaluator learns parameters.

SDK change, exactly (`crates/mcle-sdk/src/meta.rs`):

```rust
/// One permission an operation needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permission {
    pub action: IamAction,
    /// Template over the request. `{a.b}` reaches into the body, `{a[].b}` yields one check per
    /// element, `{a{}}` one per key of an object; the special keys of `resource` still work.
    pub resource: &'static str,
    pub check: Check,
    /// Context added for this check only, as `(key, value)`.
    pub context: &'static [(&'static str, &'static str)],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    /// Always; a value the request lacks becomes `*`.
    Always,
    /// Only if the request sends every value the template names.
    IfSent,
    /// As `IfSent`, and only an explicit deny refuses.
    DenyOnly,
}

pub struct OpMeta {
    // ... existing fields ...
    /// Empty: check `iam_action` on `resource`. Otherwise check exactly these; `iam_action` and
    /// `resource` still name the operation in logs, coverage and faults.
    pub permissions: &'static [Permission],
}
```

`crates/mcle-sdk/src/io.rs` gains:

```rust
impl OpInput {
    /// Every value at `path`, with `[]` and `{}` fanned out. `None` in the list stands for a
    /// value that is there but is not a string.
    pub fn lookup_all(&self, path: &str) -> Vec<Option<String>>;
}
```

`AuthzRequest`, `Decision` and `AuthzEvaluator` do not change. `DenyOnly` is passed as the context
key `mcle:deny-only`, which the AWS evaluator honours.

In a manifest:

```toml
[ops.TransactWriteItems]
resource = "template:*"
permissions = [
  { action = "dynamodb:PutItem", resource = "{TransactItems[].Put.TableName}", check = "if-sent" },
  { action = "dynamodb:DeleteItem", resource = "{TransactItems[].Delete.TableName}", check = "if-sent" },
  # Update, ConditionCheck alike
]

[ops.CopyObject]
resource = "template:{Bucket}/{Key}"
permissions = [
  { action = "s3:PutObject", resource = "{Bucket}/{Key}" },
  { action = "s3:GetObject", resource = "{copy-source}" },
]

[ops.RunTask]
permissions = [
  { action = "ecs:RunTask", resource = "{taskDefinition}" },
  { action = "iam:PassRole", resource = "{overrides.taskRoleArn}", check = "if-sent",
    context = { "iam:PassedToService" = "ecs-tasks.amazonaws.com" } },
]
```

Rules that keep it from failing open:

- A path with two placeholders under the same `[]` pairs them per element.
- A value of the wrong JSON type is checked as `*`, never skipped.
- At most 200 checks per request, above any API's own list limit; more is refused.
- `copy-source` is a special key like `host`: the header, percent-decoded, without the leading `/`
  and the `?versionId`.
- `xtask ci` resolves every path against the vendored spec's **wire** names and fails on one that
  does not exist. A member name that differs from its wire name would otherwise never match.

`mcle-iam`: `Explain` gains `#[serde(default)] also: Vec<Explain>`, and `IamEngine` a method that
records the checks of one request together. Calling `authorize` once per check would leave only
the last in the explain store. The request log and `request.resource` show the plain resource.

### B. A hook in the service

```rust
pub struct Needed { pub action: String, pub resource: Option<String>, pub context: BTreeMap<String, String> }

pub trait ServiceFacade {
    fn permissions(&self, ctx: &RequestContext, meta: &OpMeta, input: &OpInput)
        -> Option<Vec<Needed>> { None }
}
```

| | A: declared | B: hook |
|---|---|---|
| Visible to codegen, lint, coverage, `STATUS.md` | yes | no |
| Can read state (the role behind an instance profile, the key inside a ciphertext) | no | yes |
| Where the logic lives | manifest data, one interpreter | Rust in each facade, repeated per cloud |
| Runs on input not yet authorized | a fixed walker | service code |
| New syntax to learn and test | paths | none |

B is more powerful; A keeps the rule that an operation declares what it checks. State lookups stay
possible under A: the evaluator already resolves names it is handed, so an instance profile ARN can
be turned into its role there. If a case appears that neither covers, B can be added beside A.

A third design, giving the evaluator the parsed input, was rejected: every evaluator would learn
every operation, and `AuthzRequest` is recorded, so secrets in bodies would be too.

## Alternatives

Keep packing strings (`compound.rs`). No SDK change, but it cannot express lists or headers, so the
rows above stay open and the logs stay wrong.

## Migration

1. Add the types and `lookup_all`; codegen writes `permissions: &[]` for every operation. No
   behaviour changes.
2. Gateway, internal calls and streaming check the list; explain records them together.
3. Move each `passing …` template (33 lines in 12 manifests), `kms:ReEncrypt`, the copies and the
   transactions to `permissions`, with the existing SDK tests unchanged and green.
4. Delete `compound.rs` and the `passing` handling in `clouds/aws/src/lib.rs`.
5. Add nested `PassRole`, the `Batch*` tables and the copy source, each with an SDK test.

Behaviour that tightens, for the changelog: `CopyObject` needs read access to the actual source
(today any `s3:GetObject` grant will do), and nested roles start to require `iam:PassRole`. Both
only block in `enforce` mode. Manifests without `permissions` behave as before, so other clouds are
untouched.

## Cost

- One field on `OpMeta`: every generated `gen/mod.rs` changes (about 9,000 operation lines), as do
  the two hand-written literals in `engines/crud`. Branches that add services must regenerate.
- Runtime: an empty-slice test for operations that declare nothing; otherwise one evaluator call
  per check, bounded at 200.
- Static size: one slice reference (16 bytes) per operation, about 150 KB. No startup work.
- Code, estimated: SDK 60 lines, gateway and IAM 150, xtask parsing and path validation 150,
  manifests about 60 entries; about 200 lines removed.

## Decisions for the owner

1. Design A, B, or A now with B later.
2. Whether a check beyond 200 is refused (proposed) or the request is rejected as invalid.
3. Whether `permissions` should replace `iam_action`/`resource` outright in a later, larger change.
