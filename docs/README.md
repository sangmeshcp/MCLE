# MCLE documentation

The documentation is also published at <https://sangmeshcp.github.io/MCLE/>.

## Using MCLE

| Guide | Contents |
|---|---|
| [Installation](installation.md) | Release binaries, container image, building from source, verifying releases |
| [Releasing](releasing.md) | Cutting a release, publishing to the package registries, account setup |
| [Getting started](getting-started.md) | Start the emulator and connect each cloud's SDKs and CLIs |
| [Configuration](configuration.md) | Flags, environment variables, HTTPS, IAM modes, determinism, management API |
| [Permissions per operation](permissions.md) | Declaring every check an operation needs under `--iam enforce` |
| [Testing and CI](testing.md) | `mcle run`, coverage reports, sandboxes, fault injection, state snapshots, GitHub Actions |
| [Seed files](seeding.md) | Resources, permissions and functions created at startup, on every cloud |
| [Terraform](terraform.md) | `mcle tf`, supported providers and versions, the fixture suite |
| [Pulumi](pulumi.md) | `mcle run --proxy -- pulumi up`, and what of it is tested |
| [Recording a real cloud](record-and-parity.md) | `mcle record` and `mcle parity check` |
| [Test libraries](test-libraries.md) | Python, Go, Java, .NET, Node.js and Rust helpers |
| [Coding agents](agents.md) | Instructions to give a coding agent that tests with MCLE |
| [Migrating from LocalStack](migrating-from-localstack.md) | Settings, init hooks, IDs, persistence and what is missing |
| [Identity](identity.md) | Token, metadata and federation endpoints; CI identity tokens |
| [Compatibility](compatibility.md) | Fidelity levels, supported client versions, upstream API tracking |

## Services

| Guide | Contents |
|---|---|
| [Overview](services/index.md) | Which services serve a data plane, by capability and cloud |
| [Object storage](services/storage.md) | Versioning, multipart uploads, notifications and lifecycle |
| [Messaging and streaming](services/messaging.md) | Queues, topics, streams, Kafka and AMQP |
| [Event connectors](services/connectors.md) | EventBridge Scheduler and other services that move events |
| [Workflows](services/workflows.md) | Step Functions and Google Workflows |
| [Functions](services/functions.md) | Running function code and its triggers |
| [Containers](services/containers.md) | Running container services and jobs |
| [Kubernetes](services/kubernetes.md) | Real clusters for EKS, AKS, GKE, OKE and IKS (`--kubernetes`) |
| [Secrets, keys and configuration](services/secrets.md) | Secret versions, real cryptography, configuration values |
| [Amazon MQ](services/amazon-mq.md) | ActiveMQ and RabbitMQ brokers |
| [Databases](services/databases.md) | Document and key-value databases, relational databases, caches, Bigtable, Spanner and BigQuery |
| [DocumentDB and Neptune](services/documentdb-neptune.md) | Clusters through the RDS API, with stand-in data servers |
| [Email and SMS](services/mail.md) | Captured mail, the mailbox, SES |
| [User sign-up and sign-in](services/user-identity.md) | Cognito user pools, tokens and JWKS |
| [Container registries](services/registry.md) | Pushing and pulling images |
| [Logs, metrics and traces](services/telemetry.md) | Ingestion, query languages, alarms and OTLP export |
| [DNS and load balancers](services/networking.md) | The DNS server, load balancer rules and function URLs |
| [Virtual machines and disks](services/virtual-machines.md) | Azure power states, managed disks and references, without running machines |
| [CloudFormation](services/cloudformation.md) | Stacks, change sets, CDK and the supported resource types |
| [ARM template deployments](services/arm-deployments.md) | Resource group deployments, validate and what-if |
| [Model APIs](services/ai.md) | Bedrock and other model APIs, answered by a stub or a local server |
| [Reference apps](reference-apps.md) | One application per cloud, from Terraform to telemetry |

## Reference

| Document | Contents |
|---|---|
| [STATUS.md](../STATUS.md) | Every service and operation with its fidelity level (generated) |
| [CHANGELOG.md](../CHANGELOG.md) | Notable changes in each release |
| [Fidelity report](fidelity.md) | Per service, what works and what proves it (generated) |
| [Known gaps](known-gaps.md) | Every operation at L0 or L1 (generated) |
| [coverage.json](../coverage/coverage.json), [llms.txt](../llms.txt) | Fidelity levels and a documentation index for tools (generated) |
| [Examples](../examples) | Small programs for each cloud, run in CI |

## Developing MCLE

| Document | Contents |
|---|---|
| [CONTRIBUTING.md](../CONTRIBUTING.md) | Development setup, project layout, adding services and Terraform resource types |
| [DESIGN.md](../DESIGN.md) | Architecture, principles and the extension model |
| [Decision records](decisions/README.md) | Why things are the way they are |
| [RFCs](../rfcs) | Proposals for changes to the plugin SDK, core types and engine traits |
