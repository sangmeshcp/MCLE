# Services

MCLE serves the control plane of every service listed in [STATUS.md][status], so SDKs,
CLIs and Terraform can create and manage resources. For the services below it also serves
the data plane: objects can be stored, messages sent, functions invoked and databases
queried, with the cloud's own behaviour.

Behaviour that several clouds share lives in one engine. The S3, Blob, Cloud Storage, OCI
Object Storage and IBM COS facades, for example, all store objects in the object engine, so
versioning, conditional requests and multipart uploads work the same way underneath and
differ only in each cloud's shapes and errors.

| Capability | AWS | Azure | Google Cloud | OCI | IBM Cloud |
|---|---|---|---|---|---|
| [Object storage](storage.md) | S3 | Blob storage | Cloud Storage | Object Storage | Cloud Object Storage |
| [Queues and topics](messaging.md) | SQS, SNS, EventBridge | Queue storage, Service Bus, Event Grid | Pub/Sub, Cloud Tasks | Queue, Notifications, Events | Event Notifications |
| [Streams](messaging.md#streams) | Kinesis Data Streams | Event Hubs | Managed Kafka | Streaming | Event Streams |
| [Functions](functions.md) | Lambda, function URLs | Azure Functions | Cloud Functions | Functions | Code Engine functions |
| [Secrets, keys and configuration](secrets.md) | Secrets Manager, KMS, Parameter Store, AppConfig | Key Vault, App Configuration | Secret Manager, Cloud KMS, Parameter Manager, Certificate Manager | Vault secrets, Key Management, Certificates | Secrets Manager, Key Protect, App Configuration |
| [Databases](databases.md) | DynamoDB, RDS, ElastiCache, DAX, OpenSearch Service, MemoryDB | Cosmos DB, Table storage, Azure SQL, PostgreSQL, Cache for Redis, MySQL, AI Search (management) | Firestore, Datastore, Cloud SQL, AlloyDB, Memorystore | NoSQL Database, MySQL HeatWave, Cache, Search with OpenSearch | Cloudant, Cloud Databases |
| [Containers](containers.md) | ECS, App Runner | Container Apps, Container Instances | Cloud Run | Container Instances | Code Engine apps and jobs |
| [Container registries](registry.md) | ECR | ACR (registry port only) | Artifact Registry | Container Registry | Container Registry |
| [Logs, metrics and traces](telemetry.md) | CloudWatch, CloudWatch Logs, X-Ray | Azure Monitor, Log Analytics, Application Insights | Cloud Logging, Monitoring, Trace | Logging, Monitoring | Cloud Logs, Cloud Monitoring |
| [Analytics](analytics.md) | Glue, Athena, EMR, Managed Flink, MWAA, Redshift (code runs only with `--sidecars`) | — | — | — | — |
| Template deployments | [CloudFormation](cloudformation.md) | [ARM](arm-deployments.md) | — | — | — |
| Model APIs | [Bedrock](ai.md) | [Azure OpenAI](ai.md#azure-openai) | [Vertex AI](ai.md#vertex-ai) | [Generative AI](ai.md#oci-generative-ai) | [watsonx.ai](ai.md#ibm-watsonxai) |
| [DNS and load balancers](networking.md) | Route 53, Application Load Balancer | DNS, Private DNS | Cloud DNS | DNS | DNS Services, Internet Services |
| [Virtual machines and disks](virtual-machines.md) | — | Virtual machines, managed disks (no machine runs) | — | — | — |
| [Email and SMS](mail.md) | SES, SNS SMS | Communication Services Email and SMS | — | Email Delivery | — |
| [Kubernetes](kubernetes.md) (`--kubernetes`) | EKS | AKS | GKE | OKE | IBM Cloud Kubernetes Service (OpenShift clusters are records) |
| [Workflows](workflows.md) | Step Functions | Logic Apps, Data Factory, Synapse (records only) | Workflows, Dataflow (records only) | Data Flow (records only) | — |
| [Event connectors](connectors.md) | EventBridge Scheduler and Pipes, Firehose | — | Eventarc | Connector Hub | — |
| [User sign-up and sign-in](user-identity.md) | Cognito, IAM Identity Center | Entra app registrations | Identity Platform | — | — |

Events flow between services as they do in the cloud. An S3 upload can notify an SQS queue,
an SNS topic, EventBridge or a Lambda function; a Pub/Sub message can trigger a Cloud
Function; Blob events reach Event Grid subscriptions. Any Kafka client can use the
[Kafka wire server](messaging.md#kafka). See
[0027](../decisions/0027-object-events-lifecycle.md).

The fidelity of each operation, from CRUD to functional, is listed in [STATUS.md][status].
A call that MCLE does not fully emulate is flagged in the [coverage report](../testing.md#coverage-report).

[status]: https://github.com/sangmeshcp/MCLE/blob/main/STATUS.md
