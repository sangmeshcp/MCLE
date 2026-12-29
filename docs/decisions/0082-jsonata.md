# 0082: JSONata in Step Functions, without a crate

RFC 0012 refused `QueryLanguage: JSONata` because no JSONata crate is approved. The Step
Functions facade now has its own evaluator (`services/aws/sfn/src/jsonata`), written from the
documentation at docs.jsonata.org. No source of `jsonata-js/jsonata` was translated; its public
test cases are used as data (`services/aws/sfn/tests/data`, MIT, notice recorded there). The
engine is unchanged: JSONata is one more form of the facade's expressions.

## Result against the test suite

jsonata-js 2.1.0: **1627 of 1655 cases pass (98.3 %)**. The 28 failures:

- 12 use `$eval`, which Step Functions does not offer and MCLE refuses.
- 2 are not valid Unicode (lone surrogates), which a JSON request cannot carry here.
- 2 count a range of 10,000,000 numbers, above MCLE's memory budget for one expression.
- 12 are edge behaviour that differs: `%` after `@`/`#` bindings (4), `%` inside an array
  constructor or under a parenthesised predicate (2), the error code of `%()` (2), `$@$i`,
  the words for `1e46`, the error code of `$.7a`, and one grouping whose two errors are
  reported in the other order.

The number is from the run; rerun it as described in `tests/data/README.md`.

## Choices

- **Regular expressions** are MCLE's own (a Pike VM), because no `regex` crate is in the
  dependency tree. Matching is linear, so a pattern cannot backtrack for ever. Backreferences
  and lookaround are refused.
- **Limits** per expression: 2 s, 5,000,000 steps, 2,000 levels of recursion, values of 512
  levels and about 4,000,000 items, on a 64 MiB stack of its own; 3 s for all expressions of
  one field. Calls in tail position do not add depth. Exceeding one raises
  `States.QueryEvaluationError` [VERIFY what AWS raises for a runaway expression].
- **Object keys** are read in sorted order, as the request's JSON is held that way, so `$keys`,
  `$each` and `$spread` of input data list them sorted rather than in document order.
- A name or `$`/`$$` at the top level of an expression is refused at creation, as Step
  Functions documents, and so are `$eval`, `$states.result` and `$states.errorOutput` outside
  the fields that have them.
- `$random` and `$uuid` draw from the execution's seed, so a replay gives the same values.
  `$now()` and `$millis()` follow the server's clock.

## TestState and aliases

`TestState` parses with the same code as `CreateStateMachine`, so the two agree with
`ValidateStateMachineDefinition`. A `Wait` is not slept through. Activities, `.sync`,
`.waitForTaskToken`, `Map` and `Parallel` need a `mock`; `context` and `stateConfiguration` are
refused.

Aliases route each new execution to a version by weight. A version an alias names cannot be
deleted.

## [VERIFY]

- The wording of definition diagnostics and of `States.QueryEvaluationError` causes.
- The resource AWS authorizes `CreateStateMachineAlias` against; MCLE uses the scope.
- Whether AWS refuses a `{%` string without a closing `%}` or keeps it as text; MCLE refuses.
