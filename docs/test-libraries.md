# Test libraries

Helpers that run MCLE from a test suite and assert on what the code under test did with it:

| Language | What | Where |
|---|---|---|
| Python | pytest plugin and client | `integrations/python` |
| Go | `mcletest` package | `integrations/go` |
| Java | JUnit 5 extension and client | `integrations/java` |
| .NET | xUnit fixture and client | `integrations/dotnet` |
| Node.js | Client and Jest, Vitest and `node:test` hooks | `integrations/node` |
| Rust | `mcle-embed`, the emulator inside the test process | `crates/mcle-embed` |

The Python and Go libraries are published from MCLE 0.2.0. The Java, .NET and Node.js
libraries are not published yet, and `mcle-embed` is used from this repository. Release v0.1.0 does not have the management API they rely on. Before 0.2.0, or to
use unreleased changes, install them from a clone with a binary built from the same checkout
(`cargo build -p mcle-cli`).

## What they do

All of them can reset state, create sandboxes, read `messages`, `invocations`, `mailbox` and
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

The names follow each language: `assertNoGaps` in Java and Node.js, `AssertNoGapsAsync` in .NET.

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
# From a clone; not on PyPI yet.
pip install ./integrations/python
pip install "./integrations/python[testcontainers]"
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

## Java

Java 11 or later, Linux or macOS. Not on Maven Central yet; from a clone, with a binary built
from it:

```sh
mvn -f integrations/java/pom.xml install -DskipTests
```

then add `io.github.sangmeshcp:mcle-testing:0.1.0` to your tests.

```java
@ExtendWith(McleExtension.class)
class OrderTest {
    @Test
    void orderIsQueued(McleSandbox mcle) {
        try (SqsClient sqs = SqsClient.builder()
                .endpointOverride(URI.create(mcle.url()))
                .region(Region.of(mcle.region()))
                .credentialsProvider(StaticCredentialsProvider.create(
                        AwsBasicCredentials.create(mcle.accessKey(), mcle.secretAccessKey())))
                .build()) {
            placeOrder(sqs); // the code under test
        }
        assertEquals(1, mcle.messages(Filter.all().name("orders")).size());
        mcle.assertNoGaps(Level.L2);
    }
}
```

A `McleSandbox` parameter is a new sandbox for the test, and `McleInstance` the instance, of
which there is one per test JVM. As with `mcle_sandbox`, the default sandbox of an instance the
extension started is reset before each sandbox; with parallel tests, or to keep what a
`@BeforeAll` created there, register `McleExtension.builder().keepDefaultState().build()`.
A JVM cannot change its environment, so give clients the endpoint and keys as above. Other
clouds' clients send `mcle.headers()`.

`mcle-testing-testcontainers` has `McleContainer`, for an image built from the repository.

!!! note "Google's Java API client and gzip"
    MCLE does not accept gzip-compressed JSON request bodies on the Google Cloud REST APIs yet,
    which clients built on `google-api-client`, such as `google-cloud-storage`, send. The `gax`
    REST transport, used here with Secret Manager, does not compress.

## .NET

.NET 8, Linux or macOS. Not on NuGet yet; from a clone, reference the project:

```sh
dotnet add reference /path/to/MCLE/integrations/dotnet/Mcle.Testing
```

```csharp
public class OrderTests(McleFixture fixture) : IClassFixture<McleFixture>
{
    [Fact]
    public async Task OrderIsQueued()
    {
        await using var mcle = await fixture.CreateSandboxAsync();
        using var sqs = new AmazonSQSClient(
            new BasicAWSCredentials(mcle.AccessKey, mcle.SecretAccessKey),
            new AmazonSQSConfig { ServiceURL = mcle.Url, AuthenticationRegion = mcle.Region });

        await PlaceOrder(sqs); // the code under test

        Assert.Single(await mcle.MessagesAsync(new Filter { Name = "orders" }));
        await mcle.AssertNoGapsAsync(Level.L2);
    }
}
```

The fixture runs one instance, and resets its default sandbox before each sandbox unless a
derived fixture sets `KeepDefaultState`. It has no dependency on a test framework: any that
disposes it will do. `await mcle.ApplyEnvAsync()` sets the variables of `mcle env` in the process
until disposed; do not use it while tests run in parallel. The library uses only .NET itself.

`Mcle.Testing.Testcontainers` has `McleContainer`, for an image built from the repository.

## Node.js

Node 18 or later, Linux or macOS, ESM or CommonJS. Not on npm yet; from a clone:

```sh
(cd integrations/node && npm ci && npm pack)
npm install --save-dev /path/to/MCLE/integrations/node/mcle-testing-0.1.0.tgz
```

```js
import { SQSClient } from '@aws-sdk/client-sqs'
import { useMcle } from 'mcle-testing'
import { afterAll, afterEach, beforeAll, beforeEach, expect, test } from 'vitest'

// Jest: the same hooks, which are global. node:test: pass before and after.
const mcle = useMcle({ beforeAll, afterAll, beforeEach, afterEach })

test('order is queued', async () => {
  await placeOrder(new SQSClient({})) // the code under test
  expect(await mcle.sandbox.messages({ name: 'orders' })).toHaveLength(1)
  await mcle.sandbox.assertNoGaps('L2')
})
```

`useMcle` runs one instance for the tests around it and gives each a sandbox, with the variables
of `mcle env` in `process.env`; turn that off with `setEnv: false` for concurrent tests, and see
`keepDefaultState`. `start()` returns an instance to manage yourself. The binary is `MCLE_BIN`
if set, else that of the `mcle` package if your project has it, else `mcle` on `PATH`. The
library has no runtime dependencies.

The separate package in `integrations/node/testcontainers` has `startContainer(image)`.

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
