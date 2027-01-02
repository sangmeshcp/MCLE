# Decisions

Records of choices made while building MCLE: context, decision, consequences. Add one when a
choice is not obvious from the code or DESIGN.md, or when a `[VERIFY]` item is confirmed.

| # | Decision |
|---|---|
| [0001](0001-p0-foundation.md) | P0 foundation: verified items and deviations |
| [0002](0002-licence.md) | Licence |
| [0003](0003-vendored-specs.md) | Vendored upstream specs |
| [0004](0004-typed-codegen-and-conformance.md) | Typed codegen and conformance kit |
| [0005](0005-release-pipeline.md) | Release pipeline |
| [0006](0006-persistence-snapshots.md) | Persistence: versioned snapshots (DESIGN.md §22.7) |
| [0007](0007-tls.md) | TLS on the shared port |
| [0008](0008-identity-flows.md) | Identity flows confirmed against official SDKs (DESIGN.md §9.1) |
| [0009](0009-aws-protocols.md) | AWS protocol families for generic L1 (DESIGN.md §14.3–14.4) |
| [0010](0010-aws-iam-evaluation.md) | AWS IAM control plane and policy evaluation (DESIGN.md §9.2–9.3) |
| [0011](0011-azure-rbac.md) | Azure RBAC (DESIGN.md §9.2–9.3) |
| [0012](0012-gcp-iam.md) | GCP IAM (DESIGN.md §9.2–9.3) |
| [0013](0013-oci-iam.md) | OCI Identity and policies (DESIGN.md §9.2–9.3) |
| [0014](0014-ibm-iam.md) | IBM Cloud IAM (DESIGN.md §9.2–9.3) |
| [0015](0015-aws-rpcv2-cbor.md) | AWS rpcv2 CBOR protocol |
| [0016](0016-upstream-tracking.md) | Following upstream API changes, keeping old clients working |
| [0017](0017-azurerm-terraform.md) | Running the azurerm provider against MCLE |
| [0018](0018-google-terraform.md) | Running the google provider against MCLE |
| [0019](0019-oci-terraform.md) | Running the oracle/oci provider and its published modules against MCLE |
| [0020](0020-ibm-terraform.md) | Running the IBM-Cloud/ibm provider against MCLE |
| [0021](0021-mcle-tf.md) | `mcle tf`: Terraform with unmodified provider blocks |
| [0022](0022-secrets-engine.md) | The secrets engine |
| [0023](0023-object-engine.md) | The object engine |
| [0024](0024-messaging-engines.md) | Queues and pub/sub on every cloud |
| [0025](0025-iam-enforce.md) | IAM enforce mode: native errors and AWS resource policies |
| [0026](0026-iam-guardrails.md) | IAM guardrails and conditions on every cloud |
| [0027](0027-object-events-lifecycle.md) | Object notifications and lifecycle on every cloud |
| [0028](0028-kms-engine.md) | The KMS engine |
| [0029](0029-config-engine.md) | The config engine |
| [0030](0030-functions-runtime.md) | The functions runtime |
| [0031](0031-log-engine.md) | The log engine |
| [0032](0032-kafka-wire.md) | The Kafka wire server |
| [0033](0033-amqp-wire.md) | The AMQP wire server for Event Hubs |
| [0034](0034-service-bus-amqp.md) | Service Bus over AMQP |
| [0035](0035-registry.md) | The registry engine and OCI distribution server |
| [0036](0036-kvdoc.md) | The kvdoc engine and DynamoDB items |
| [0037](0037-dbserver.md) | Database and cache servers |
| [0038](0038-telemetry.md) | The telemetry engine and OTLP export |
| [0039](0039-telemetry-query-languages.md) | Telemetry data planes on Azure, OCI and IBM |
| [0040](0040-dns-server.md) | The DNS engine and server |
| [0041](0041-http-endpoints.md) | Load balancer and function URL endpoints |
| [0042](0042-docs-site.md) | The documentation site |
| [0043](0043-test-sdk-additions.md) | Test SDKs added for the Phase B promotions |
| [0044](0044-azure-management-test-sdks.md) | Azure management SDKs for the remaining Azure L2 promotions |
| [0045](0045-gcp-management-test-sdks.md) | GCP management SDKs for the remaining GCP L2 promotions |
| [0046](0046-postgresql-flexible-test-sdk.md) | PostgreSQL Flexible Server SDK for Entra administrator tests |
| [0047](0047-wave2-specs.md) | Specs to vendor for Wave 2 (proposed) |
| [0048](0048-api-gateway.md) | API Gateway specs and invoke URLs |
| [0049](0049-mail.md) | Mail engine limits and behaviour |
| [0050](0050-gcp-permission-names.md) | Google Cloud permission names |
| [0051](0051-resource-scoped-access.md) | Resource-scoped access in AWS, Azure, OCI and IBM Cloud |
| [0052](0052-workflows.md) | Workflow engine facades: where MCLE differs |
| [0053](0053-declared-permissions.md) | Several permissions per operation: choices and what is not checked |
| [0054](0054-user-identity.md) | End-user identity: what is not confirmed against live clouds |
| [0055](0055-event-connectors.md) | Event connectors: time zones, shared calls, egress |
| [0056](0056-ai-gateway.md) | AI gateway: stub marking, streaming and the model catalog |
| [0057](0057-storage-grpc.md) | Cloud Storage gRPC: mapping onto the JSON API operations |
| [0058](0058-remaining-l1.md) | Operations of core services left at L1 |
| [0059](0059-engine-image-licences.md) | Engine and runtime image licences |
| [0060](0060-per-instance-runtime.md) | Per-instance function host and sidecars |
| [0061](0061-websocket-upgrades.md) | WebSocket upgrades and API Gateway WebSocket APIs |
| [0062](0062-ibm-test-clients.md) | IBM's own clients as test dependencies |
| [0063](0063-google-data-engines.md) | Bigtable, Spanner and BigQuery on emulators |
| [0064](0064-function-containers.md) | Function containers: where RFC 0009 was departed from |
| [0065](0065-container-workloads.md) | Container workloads |
| [0066](0066-kubernetes.md) | Kubernetes clusters and the Azure Functions host |
| [0067](0067-engine-databases.md) | OpenSearch, MemoryDB and Azure MySQL Flexible Server |
| [0068](0068-reference-apps.md) | The reference apps, and the gaps they found |
| [0069](0069-azure-aws-depth.md) | Azure and AWS depth: from stored to behaving |
| [0070](0070-gcp-ibm-oci-depth.md) | Depth for Google Cloud, IBM Cloud and OCI |
| [0071](0071-fidelity-evidence.md) | Fidelity report, budgets and provider acceptance tests |
| [0072](0072-record-and-parity.md) | Record and parity: what is modelled, kept and counted as L3 |
| [0073](0073-ibm-clients.md) | IBM Cloud clients for Kubernetes Service and watsonx.ai |
| [0074](0074-aws-gaps-after-0071.md) | The AWS gaps left open after the fidelity runs |
| [0075](0075-reach-proxy-parity-gcs.md) | `run --proxy`, parity scenarios for four clouds, the GCS XML API |
| [0076](0076-gcp-identity-claims.md) | Google identity claims, project numbers and function catch-all routes |
| [0077](0077-ibm-terraform-types.md) | The IBM Terraform types that had no fixture |
| [0078](0078-aws-wave-8.md) | SAM transform, API Gateway domains, EC2 keys, images and networking, PartiQL, KMS grants, cross-account resource policies |
| [0079](0079-azure-wave-8.md) | Azure: Blob and Key Vault data planes, and the most used control-plane gaps |
| [0080](0080-gcp-wave-8.md) | Google Cloud: API Gateway, Scheduler delivery, Compute, Monitoring, Firestore admin |
| [0081](0081-ibm-oci-wave-8.md) | IBM and Oracle: Code Engine, VPC, retention, replication, Functions work requests |
| [0082](0082-jsonata.md) | A JSONata evaluator for Step Functions, without a dependency |
| [0083](0083-release-gate-items.md) | Release gate: provider acceptance tests, a service built outside MCLE, the SDK 1.0 review, other CI systems |
| [0084](0084-aws-tier-1.md) | AWS: Step Functions Map Runs and redrive, Cognito, ELBv2, Route 53, Auto Scaling, SES and others, and where they stop |
| [0085](0085-gcp-wave-8-part-2.md) | Google Cloud: Pub/Sub schemas, Cloud Storage protection, Logging sinks, Compute lists |
| [0086](0086-oci-wave-8-part-2.md) | Oracle Cloud: pre-authenticated requests, storage tiers and the most used control-plane gaps |
| [0087](0087-ibm-wave-8-part-2.md) | IBM Cloud: the most used control-plane gaps |
| [0088](0088-simultaneous-changes.md) | Simultaneous changes: record locks, one turn per service, etag checks |
| [0089](0089-aws-catalogue.md) | X-Ray, IAM Identity Center, App Runner, Glue, Athena and Redshift |
| [0090](0090-azure-google-catalogue.md) | Azure and Google Cloud services named in DESIGN §12.3 |
| [0091](0091-oci-ibm-catalogue.md) | OCI and IBM services named in DESIGN §12.3; IBM Data Engine is withdrawn and not built |
| [0092](0092-platform-items.md) | Platform items: state backends, faults, logs and node labels, signature checks, CI and build tools, Pulumi |
| [0093](0093-seeds-and-module-tests.md) | Seed files for five clouds and the owner key; Terratest values, module upgrade tests, Crossplane |
| [0094](0094-terraform-state-dependencies.md) | `mcle tf deps`: how applied Terraform states are linked and compared |
| [0095](0095-cloudfront-edge.md) | CloudFront Functions, distributions that serve requests, and Lambda@Edge |
| [0096](0096-ibm-file-share-defaults.md) | Defaults of IBM VPC file shares |
| [0097](0097-brokers-documentdb-neptune.md) | Amazon MQ brokers, and DocumentDB and Neptune as RDS engines, with their stand-in images |
| [0098](0098-analytics-engines.md) | Spark, Flink, Airflow and Trino behind EMR, Glue, Managed Flink, MWAA and Athena |
