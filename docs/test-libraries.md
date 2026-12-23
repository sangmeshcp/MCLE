# Test libraries

Helpers that run MCLE from a test suite and assert on what the code under test did with it:

| Language | What | Where |
|---|---|---|
| Python | pytest plugin and client | `integrations/python` |
| Go | `mcletest` package | `integrations/go` |
| Rust | `mcle-embed`, the emulator inside the test process | `crates/mcle-embed` |

The Python and Go libraries are published from MCLE 0.2.0; `mcle-embed` is used from this
repository. Release v0.1.0 does not have the management API they rely on. Before 0.2.0, or to
use unreleased changes, install them from a clone with a binary built from the same checkout
(`cargo build -p mcle-cli`).

## What they do

All three can reset state, create sandboxes, read `messages`, `invocations`, `mailbox` and
`requests` (see [Inspection](configuration.md#inspection)), advance the clock, inject
[faults](testing.md#fault-injection), and **assert that there are no gaps**.

### Assert that there are no gaps

`assert_no_gaps("L2")` fails the test, naming the operations, when the code under test called
something MCLE does not emulate:

```text
AssertionError: MCLE did not emulate 1 operation(s) at L2:
  aws/athena/<unknown>: not implemented, 1 call(s)
```

At `L1` a gap is a call to a service, operation or option that MCLE does not implement. `L2`
also counts data operations that only store what they are given, as
[`--strict=L2`](testing.md#coverage-report) does. IAM denials and injected faults are
not gaps.

The assertion also fails when it saw **no calls at all**, which usually means a client is not
pointed at the emulator or the sandbox.

It can only judge what MCLE records. These are not recorded, so they cannot fail it:

- calls on the Kafka, AMQP, registry and DNS ports;
- requests that reach no enabled cloud (for example with `--clouds`);
- calls that never reach MCLE, such as a client left with its real cloud endpoint.

### Sandboxes, and clouds other than AWS

AWS SDKs reach a sandbox through its access key. Azure, Google Cloud, OCI and IBM clients
reach it only if they send the `x-mcle-sandbox` header; otherwise they land in the default
sandbox.

- On an instance the library **started itself**, calls made in the default sandbox during the
  test are read and judged together with the sandbox's own.
- On a **shared** instance (`MCLE_ENDPOINT`), they cannot be told apart from other tests'
  calls. Only the sandbox is judged, and gaps in the default sandbox are reported as a warning.
  Send the header from every non-AWS client.

Fault rules and the clock belong to the whole instance, not to a sandbox. The clock can be
advanced only when it is fixed (`MCLE_CLOCK=fixed:2030-01-01T00:00:00Z`).

## Python

```sh
pip install mcle mcle-testing                     # from 0.2.0
pip install "mcle-testing[testcontainers]"
pip install ./integrations/python                 # from a clone
```

```python
import boto3

def test_order_is_queued(mcle_sandbox):
    sqs = boto3.client("sqs")
    queue = sqs.create_queue(QueueName="orders")["QueueUrl"]

    place_order(queue)  # the code under test

    assert [m["body"] for m in mcle_sandbox.messages(name="orders")] == ['{"id": 1}']
    mcle_sandbox.assert_no_gaps("L2")
```

The `mcle` fixture lasts the session. It attaches to `MCLE_ENDPOINT` if set, else runs a
container of `MCLE_IMAGE` if set (needs the `testcontainers` extra and Docker), else runs the
binary from `MCLE_BIN` or `PATH` on free ports. With pytest-xdist each worker gets its own
instance. It sets the variables of [`mcle env`](getting-started.md) for the session and
restores them afterwards.

The `mcle_sandbox` fixture gives one test a new sandbox and points the variables at it. It
removes `AWS_PROFILE`, session tokens and `AWS_ENDPOINT_URL_*`, and discards boto3's default
session, so `boto3.client(...)` made during the test uses the sandbox. A client or session your
code created earlier keeps its old settings.

On its own instance, `mcle_sandbox` also resets the **default** sandbox before each test, so
that clouds other than AWS start empty. To keep resources that a session fixture created there,
set `mcle_keep_default_state = true` in the pytest configuration.

## Go

From 0.2.0:

```sh
go get github.com/sangmeshcp/MCLE/integrations/go@latest
```

To use a clone instead, point your module at it:

```sh
go mod edit -require=github.com/sangmeshcp/MCLE/integrations/go@v0.0.0 \
  -replace=github.com/sangmeshcp/MCLE/integrations/go=/path/to/MCLE/integrations/go
```

```go
import "github.com/sangmeshcp/MCLE/integrations/go/mcletest"

func TestOrderIsQueued(t *testing.T) {
	mcle := mcletest.Start(t) // its own process, stopped when the test ends
	mcle.Setenv()             // not with t.Parallel; use mcle.URL() there

	placeOrder(t.Context()) // the code under test

	if got := mcle.Messages(mcletest.Filter{Name: "orders"}); len(got) != 1 {
		t.Fatalf("messages: %v", got)
	}
	mcle.AssertNoGaps(mcletest.L2)
}
```

With `MCLE_ENDPOINT` set, `Start` uses a sandbox of that instance instead. To share one process
across tests, call `mcletest.New` in `TestMain` and `Sandbox(t)` in each test; do not combine
that with `t.Parallel` if the code uses clouds other than AWS. The core package uses only the
standard library.

### Testcontainers

`integrations/go/testcontainers` is a separate module (`mcletc`), so its dependencies reach
only the projects that use it:

```sh
go get github.com/sangmeshcp/MCLE/integrations/go/testcontainers@latest
```

Call `mcletc.Start(t, "ghcr.io/sangmeshcp/mcle:<version>")`. From a clone, add a `require` and
a `replace` for both modules as above and use an image built from the repository.

## Rust

```toml
[dev-dependencies]
mcle-embed = { git = "https://github.com/sangmeshcp/MCLE" }
# Fewer clouds build faster:
# mcle-embed = { git = "...", default-features = false, features = ["cloud-aws"] }
```

```rust
use mcle_embed::{Level, Mcle};

#[tokio::test]
async fn order_is_queued() -> Result<(), mcle_embed::Error> {
    let mcle = Mcle::start()?; // stopped when dropped
    place_order(mcle.url()).await; // the code under test
    assert_eq!(mcle.messages(&[("name", "orders")]).await?.len(), 1);
    mcle.assert_no_gaps(Level::L2);
    Ok(())
}
```

Nothing is written to the process environment: pass `mcle.url()` to your SDK, or
`mcle.env().await?` to a child process. Wire protocol ports are not served.

!!! warning "Several instances in one process"
    Resources, sandboxes, recorded calls, fault rules and clocks are separate. Function
    execution and database sidecars are process-wide: invocation history is shared, a function
    invoked by another service or through a URL resolves against the newest instance, and warm
    workers are shared. For tests that run functions, use one instance per process, for example
    with `cargo nextest`. [RFC 0016](../rfcs/0016-per-instance-runtime.md) proposes lifting
    this.
