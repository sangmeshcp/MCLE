# Changelog

All notable changes to MCLE are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and MCLE uses
[Semantic Versioning](https://semver.org/). Before 1.0, minor versions may change command-line
flags and the `/_mcle` management API. Such changes are listed under **Changed**.

## [Unreleased]

### AWS

- Serverless Application Repository applications, versions and change sets; Amplify Hosting, Elastic
  Beanstalk and Database Migration Service as records: nothing is built, launched or moved.
- S3 `SelectObjectContent` over CSV and JSON, and `ListDirectoryBuckets`. `ListBuckets` no longer lists
  directory buckets.
- Outbound web identity federation in IAM, and STS `GetWebIdentityToken`.
- Lake Formation settings, registered locations and permission grants, which are recorded and not
  enforced.
- Fault Injection Service experiments that stop, reboot or terminate EC2 instances and stop ECS tasks,
  with alarm stop conditions.
- IoT Core fleet indexing, dynamic thing groups, role aliases and job templates; CloudWatch composite
  alarms; Batch consumable resources; Verified Permissions with Cognito tokens and store aliases.
- IoT Core CA certificates and registration codes. `RegisterCertificate` now needs a certificate signed
  by a registered CA; use `RegisterCertificateWithoutCA` for others.
- KMS multi-Region keys (`ReplicateKey`, `UpdatePrimaryRegion`) and `DeriveSharedSecret` (P-256).
- AppConfig runs a profile's validators, and has `ValidateConfiguration`. A JSON Schema validator with a
  keyword MCLE cannot check is refused.
- Aurora DSQL, Elemental MediaConvert, S3 Files, IoT Wireless and Managed Blockchain as records: there is
  no database endpoint, transcoding, mountable file system, radio network or ledger.
- Amazon MQ: brokers, users, configurations and tags. With `--sidecars`, ActiveMQ and RabbitMQ brokers
  run and accept clients.
- Amazon DocumentDB and Neptune through the RDS API. With `--sidecars` they run on documentdb-local and
  ArcadeDB, which approximate them.
- Amazon EMR: clusters, steps, security configurations and policies. With `--sidecars`, `spark-submit`
  steps run on Apache Spark.
- AWS Glue job runs: with `--sidecars`, Spark and Python shell scripts run, without the `awsglue`
  library.
- Managed Service for Apache Flink: applications. With `--sidecars`, Flink 1.20 and 2.2 jars run.
- Amazon MWAA: environments. With `--sidecars`, Airflow 3 runs the DAGs in your bucket.
- Athena can run real queries on Trino, with `--sidecars` and `MCLE_ATHENA_QUERIES=trino`.

### Google Cloud

- Certificate Authority Service: pools, authorities, certificates and templates, with real signing and
  revocation, publishing CA certificates and revocation lists to Cloud Storage.
- Filestore and Service Directory. Filestore serves no files.
- Batch jobs whose tasks run as containers (`--sidecars`).
- Cloud Asset Inventory: `searchAllResources` and `assets.list` over 17 asset types.
- Cloud Build triggers, and Cloud Deploy pipelines, targets and custom target types. Neither runs
  anything.

### Oracle Cloud and IBM Cloud

- OCI File Storage: file systems, mount targets, exports and snapshots. No files are served.
- OCI Search: `SearchResources` over 14 resource types.
- OCI Budgets: budgets and alert rules. No spend is reported and no alert fires.
- IBM Cloud VPC file shares, mount targets and share snapshots. No files are served.

### Fixed

- RDS: a new master password now applies to a running PostgreSQL, MySQL or SQL Server database. The old
  one kept working.
- `validateOnly` is refused where MCLE has no dry run (Cloud Run, AlloyDB, Eventarc, Spanner, Monitoring
  groups, Compute Engine). It was ignored, so the change was made.

## [0.3.0] - 2027-01-02

### AWS: more services and operations

- Eight new services: CloudTrail (trails, event selectors and event data stores; calls are not
  recorded), Config (recorders, rules with custom Lambda evaluation, aggregators), Cloud Map (with
  Route 53 records), Route 53 Resolver and DNS Firewall configuration, Resource Groups with tag
  queries, RAM, the EFS control plane, and Backup (vaults, plans and selections; backup and restore
  jobs for DynamoDB tables).
- AppSync: GraphQL APIs with `APPSYNC_JS` and direct Lambda resolvers over DynamoDB, Lambda and NONE
  data sources, served by a working endpoint. VTL and subscriptions are refused.
- Batch: compute environments, queues, scheduling policies, job definitions and jobs that run as
  containers (`--sidecars`).
- Verified Permissions: policy stores, schemas, policies, templates and authorization over a documented
  subset of Cedar.
- Private CA: certificate authorities that issue and revoke real X.509 certificates.
- ACM certificates can be issued by a private CA and exported with an encrypted private key.
- Simple Workflow: domains, types, executions, decision and activity tasks, timers, signals and child
  workflows.
- IoT Core: registry, certificates, policies, topic rules and jobs, and shadows, publish and retained
  messages over HTTPS. There is no MQTT broker.
- CodeCommit repositories, commits, merges, pull requests, comments and triggers through the API.
- CodeConnections, CodeBuild, CodeDeploy, CodePipeline and CodeArtifact: the control plane. Builds,
  deployments, pipeline runs and package endpoints are refused.
- S3 Glacier vaults, archives, multipart uploads and retrieval jobs.
- Transfer Family, Account, Shield, Support and Cost Explorer: the control plane, kept as records. Cost
  reports are refused.
- Cloud Control API for 13 CloudFormation resource types, among them S3 buckets, SQS queues, DynamoDB
  tables, Lambda functions and IAM roles.
- S3 Tables: the control plane for table buckets, namespaces and tables.
- Requests whose `X-Amz-Target` carries a fully qualified namespace reach their service.
- EC2: VPN and customer gateways, transit gateway routing and peering, IPv6 and CIDR associations,
  instance profile associations, VPC endpoint services, Spot requests and fleets, dedicated hosts,
  snapshots and subnet CIDR reservations.
- New service: Classic Elastic Load Balancing (control plane only; no traffic is carried).
- Systems Manager: documents, Run Command, maintenance windows and patch baselines. Commands do not
  run, as no instance has an agent.
- ECS: container instances, attributes, `StartTask` and task sets. ECR: registry policy and scanning
  settings, lifecycle policy previews and `UntagResource`. ELBv2: listener attributes and capacity
  reservations.
- S3: object lock retention and legal holds (also enforced by lifecycle), object ACLs,
  `GetObjectAttributes`, `RestoreObject`, `RenameObject` on directory buckets and bucket policy status.
  Archived objects answer `InvalidObjectState` until they are restored.
- S3 Control: access points that serve requests, multi-region access points and Storage Lens.
- Lambda: provisioned concurrency, code signing configurations, layer version permissions, and function
  resource policies that IAM enforces.
- EventBridge: archives and replays. SNS: mobile push, captured in the mailbox.
- Secrets Manager: rotation with its four Lambda steps, replication and `ValidateResourcePolicy`.
- Kinesis: `SubscribeToShard` (ends after the records available), account and stream settings.
- DynamoDB: Kinesis streaming destinations, 2017 global tables, limits and contributor insights.
- API Gateway: OpenAPI import and export for REST and HTTP APIs, gateway responses, documentation,
  client certificates, usage and `TestInvokeMethod`.
- IAM and STS: password change, service-specific credentials, credential report, authorization details
  and federation tokens.
- Smaller additions in Organizations, Cognito, MSK, Firehose, AppConfig, Route 53, SES and Auto Scaling.
- RDS: proxies, option groups, global clusters, cluster endpoints, event subscriptions, IAM roles and
  certificates.
- CloudWatch Logs: Logs Insights queries, `ListLogGroups`, KMS key association, destinations and data
  protection policies (stored; nothing is masked). `DescribeLogGroups` now applies its name, class and
  `limit` filters.
- CloudFormation: stack sets and stack instances that deploy stacks, and the type registry (stored).
- Glue: partition indexes, user-defined functions, column statistics, the schema registry (AVRO and
  JSON), classifiers, security configurations, triggers and workflows.
- Redshift: security groups, snapshot copy and grants, audit logging settings, default parameters and
  temporary credentials. `DescribeClusterSnapshots` refuses filters it does not support.
- Athena: work group, data catalog, named query and prepared statement inputs are validated.
- CloudFront: `TestFunction` runs CloudFront Functions (`cloudfront-js-1.0` and `2.0`) in Node.js, with
  key value stores and the origin helpers, so edge code can be tested without AWS's request limits.
- CloudFront distributions answer requests on their domain name and aliases, from S3 or local origins,
  with caching, failover, error pages, response headers policies and invalidation. Lambda@Edge functions
  run on all four events ([CloudFront](docs/services/cloudfront.md)).
- New service: CloudFront KeyValueStore.
- CloudFront has eight more AWS managed policies, and those that name headers now return the names.
- The Elasticsearch Service API (2015-01-01) works on OpenSearch Service domains. A domain created
  without a version is 7.10, not 1.5.

### Azure: more services

- Resource Graph: query resources with a documented subset of KQL. Callers see only what they can read.
- Monitor: metric alerts evaluated on Application Insights metrics, action groups that notify by mail
  and webhook, and stored activity log alerts and autoscale settings.
- Virtual machine scale sets: instances, scaling, extensions and power states.
- Front Door Standard and Premium, and Azure Firewall with policies and rule collection groups: the
  control plane. They serve and filter no traffic.

### New services on every cloud

- AWS: X-Ray (traces are exported over OTLP too), IAM Identity Center, App Runner, Glue, Athena and
  Redshift. App Runner, Glue, Athena and Redshift are definitions: no container, crawler, query or
  warehouse runs ([0089](docs/decisions/0089-aws-catalogue.md)).
- Azure: Application Gateway; AI Search, Logic Apps, Data Factory, Synapse and Communication Services
  SMS as records at L1 ([0090](docs/decisions/0090-azure-google-catalogue.md)).
- Google Cloud: Certificate Manager, Managed Service for Apache Kafka and AlloyDB; Vertex AI Search
  and Dataflow at L1.
- Oracle Cloud: OCI Cache, Certificates (which issues real X.509 certificates), Connector Hub, which
  moves messages from a stream to a stream, topic, bucket or function, and Data Flow records
  ([0091](docs/decisions/0091-oci-ibm-catalogue.md)).
- IBM Cloud: the Event Streams admin REST API and REST producer; Db2 instances and OpenShift clusters
  as records.

### Testing and tools

- `mcle tf deps` reads the Terraform states of applied services and reports circular dependencies
  between them, resources managed twice, missing dependencies, and dependencies that the configuration
  no longer declares ([Terraform](docs/terraform.md#check-dependencies-between-states)).
- [Seed files](docs/seeding.md) cover all five clouds, with identities and permissions, and functions
  from local directories.
- Fault injection for failed long-running operations (Azure), short pages, connection resets,
  unavailable Kafka brokers, and function timeouts and throttling
  ([testing](docs/testing.md#fault-injection)).
- `MCLE_VERIFY_SIGNATURES=1` refuses requests signed wrongly with a key MCLE knows. Unknown keys are
  still accepted, and expiry is not checked ([identity](docs/identity.md#signature-verification)).
- `mcle logs fn <name>` prints what a function wrote. `mcle run`, `start` and `tf` take `--functions`.
- With `--kubernetes`, cluster nodes carry the labels of their node pools.
- A Jenkins shared library and a Tekton task (neither has run on a real server yet), a Gradle plugin,
  recipes for Make, Just, Turborepo, Nx, Pants and Buck2, and a Pulumi example.
- Bazel rules: `mcle_test` with clouds, seeds, snapshots, faults and IAM; `mcle_state`, which builds a
  snapshot once from a seed file or a Terraform module; `mcle_function`; and `mcle_terraform_test`.
  They fetch a release themselves ([Bazel](integrations/bazel)).
- Terraform tests in Go ([`mcletf`](docs/terraform.md#terratest)): values for Terratest's options, and
  module upgrade tests that check what a new version creates, updates, replaces and deletes, with an
  example on every cloud.
- Crossplane manifests for the AWS provider ([example](examples/crossplane)), not run on a cluster yet.
  The other clouds' providers cannot be pointed at an endpoint.
- Terraform state locking is tested on the `s3`, `azurerm`, `gcs` and `oci` backends.

### AWS: SAM, databases, networking and sign-in

- CloudFormation deploys SAM templates (`AWS::Serverless-2016-10-31`), Lambda layers included. The
  parts that are refused are listed in [0078](docs/decisions/0078-aws-wave-8.md).
- Step Functions: `QueryLanguage: JSONata`, `TestState`, state machine aliases, distributed Map with
  Map Runs, S3 item readers, batching and result writers, and `RedriveExecution`.
- DynamoDB: backups and restore, table resource policies, PartiQL.
- API Gateway: custom domains and mappings, models, request validators. VPC links are records only.
- EC2: `CreateKeyPair`, EBS snapshots, volumes from block device mappings; machine images with a
  synthetic public catalog, so `data "aws_ami"` works, and matching SSM public parameters; start, stop
  and reboot, instance status and attributes; network ACL entries, DHCP options, VPC peering, flow
  logs, network interfaces, prefix lists, egress-only gateways and regions.
- IAM: EventBridge bus policies, KMS grants, access shared between accounts, access key last use.
- Cognito: custom authentication, SMS and email MFA, devices, identity providers, developer
  identities, role mappings.
- ELBv2 listener certificates and trust stores; Route 53 health checks, delegation sets and query
  logging; Auto Scaling launch configurations, instance refresh and warm pools; SES receipt rules,
  contact lists and IP pools; CloudFront key groups; MSK configurations and cluster updates;
  AppConfig extensions; CloudWatch dashboards; smaller additions to ACM, ECR, ECS, EKS, Logs, RDS,
  Secrets Manager, SNS, SQS and WAF.

### Azure: Blob, Key Vault and control planes

- Blob Storage: leases, snapshots, append and page blobs, copy, tags, tiers, soft delete, batch.
- Key Vault: certificates, issuers, backup and restore.
- Cosmos DB: MongoDB, Gremlin, Cassandra and Table resources, server-side scripts, throughput.
- App Service: deployment slots, slot swap, settable host and function keys.
- Event Grid: domains, domain topics, event subscriptions by scope.
- Azure OpenAI: completions, and placeholder images and transcriptions.
- Role definitions and assignments at tenant scope, and 47 more built-in roles, `Log Analytics
  Reader` among them. Consumption budgets are validated and at L2.
- Key regeneration for Service Bus, Event Hubs and Redis; Redis access policies; file shares and
  encryption scopes; Log Analytics workspace resources; PostgreSQL on-demand backups and virtual
  endpoints.

### Google Cloud: storage, messaging, logging and compute

- New services: API Gateway and API Keys.
- Pub/Sub: snapshots, seek, and schemas with message validation.
- Cloud Storage: soft delete and restore, retention, holds, HMAC keys, folders and managed folders,
  anywhere caches.
- Cloud Storage object and default object ACLs. They are kept and returned, and grant no access.
- Cloud Logging: sinks deliver to Pub/Sub, Cloud Storage and BigQuery (with a BigQuery emulator);
  exclusions, log buckets, views and links.
- Cloud Scheduler: `jobs.run` calls its HTTP or Pub/Sub target.
- Compute: snapshots, images, instance groups, autoscalers, load balancing, aggregated lists,
  resource IAM policies, backend health.
- Monitoring uptime checks, groups, snoozes and SLOs; Firestore databases, indexes, backup
  schedules and partition queries; Cloud SQL backups and clones; Resource Manager folders and tags;
  BigQuery routines; Artifact Registry rules; Cloud Tasks `buffer`; Eventarc channels and Service
  Networking peered DNS domains as records.

### Oracle Cloud: storage, networking and operations

- Object Storage: pre-authenticated requests, storage tiers, `RestoreObjects`, bulk delete,
  retention rules, replication, `CopyObject`.
- Load Balancing: ICMP health checks (`icmpConfig`), routing policies, cipher suites.
- DNS steering policies, views, resolvers and TSIG keys; Core images, instance pools and
  configurations, private IPs and volume backups; Queue consumer groups; Streaming connect
  harnesses; Vault secret rotation; Identity user credentials, tag defaults and network sources;
  Kubernetes Engine add-ons and virtual node pools; Monitoring alarm suppressions; Functions work
  requests. Autonomous Database backups are records only.

### IBM Cloud: identity, VPC and Code Engine

- Code Engine config maps and secrets; access group and claim rules; locks on API keys and service
  IDs; user invitations.
- VPC snapshots, flow logs, instance templates, volume attachments, instance groups, VPN gateways,
  load balancer listener policies, endpoint gateways, public address ranges, dedicated hosts,
  placement groups and custom images. VPN connections stay `down`: no traffic is modelled.
- Code Engine builds (a run fails and says that MCLE builds no images), bindings, domain mappings,
  data stores and outbound destinations.
- Secrets Manager locks, automatic rotation and configurations; Cloudant attachments, design and
  local documents, security and partitions; Event Notifications templates, integrations and SMTP;
  DNS Services custom resolvers with cache clearing, forwarding rules and load balancers.
- IAM account settings, trusted profile links and custom roles; Key Protect aliases and policies;
  Container Registry retention and quotas; Global Tagging `create_tag`.
- Cloud Logs queries, Activity Tracker Event Routing and Logs Routing are L2, tested with IBM's Go
  clients.
- The 50 most-used Terraform types all run. `ibm_code_engine_function` takes the place of
  `ibm_function_namespace` in that list: IBM has withdrawn Cloud Functions.

### Building on MCLE

- `examples/external-plugin`: a service built outside MCLE, and `TestServer::start_plugins` in
  `mcle-testkit` to test one. `mcle-sdk` has no stability promise yet
  ([review](docs/sdk-1.0-review.md)).
- Google's and Microsoft's own Terraform provider tests run nightly against MCLE, report-only.
- CircleCI, Buildkite and Bazel files for the reference apps. They have not yet run on those systems.

### IBM Cloud: more of the Terraform provider

- Seven more of the most-used `IBM-Cloud/ibm` types run unmodified (tested with provider 1.x):
  `ibm_container_vpc_cluster`, `ibm_container_vpc_worker_pool`, `ibm_database`,
  `ibm_event_streams_topic`, `ibm_cis_domain`, `ibm_cis_dns_record` and
  `ibm_logs_router_target`. `ibm_function_namespace` is not emulated: IBM has withdrawn Cloud
  Functions.
- Kubernetes Service clusters have worker pools, zones and workers. Creating a cluster now needs
  a default pool with a VPC, subnet and at least one worker, as IBM's does.
- New services `ibm/cis` (zones and DNS records, served by MCLE's DNS server) and
  `ibm/logs-router` (v3 targets; nothing is routed).
- Event Streams instances and their service credentials lead Kafka clients to MCLE's broker.
- Kafka: `DescribeConfigs`, `AlterConfigs`, `IncrementalAlterConfigs` and `CreatePartitions`,
  for every cloud's clients.

### IBM Cloud: Kubernetes Service and watsonx.ai

- `ibm/containers` is L2, tested with IBM's Go client, except `getRBACStatus`. A cluster now
  reports `lifecycle` without `--kubernetes`; the v2 clients read the master's state from it.
- `ibm/watsonx` is L2, tested with `ibm-watsonx-ai` on its ordinary IBM Cloud URL. It has a
  requirements file and CI job of its own.
- watsonx: project lookup (`GET /v2/projects/{id}`), and both lookups on the
  `dataplatform.cloud.ibm.com` host. A space no longer reports an empty `compute` list, which the
  client could not read.

### Containers (`--sidecars`)

- An embedded instance removes, when it starts, the containers that a killed one left.
- Containers are labelled with the machine and process namespace that made them, and one made
  elsewhere is no longer removed as an orphan when a container engine is shared.
- Redis and SQL Server passwords, and the statements that create database users, are no longer
  on any command line: they go in the environment or on standard input. A Redis or Valkey image
  set by `MCLE_SIDECAR_IMAGE_REDIS` needs `sh` when a password is set.

### Cloud Storage: XML API and signed URLs

- `GET`, `HEAD`, `PUT` and `DELETE` of an object work over the XML API on
  `storage.googleapis.com` (use `mcle run --proxy`), and V4 signed URLs work there and on the
  emulator's address. Signatures are not verified; expiry is.
- With `MCLE_IAM=enforce` an upload is judged on the object's name, so conditions and denies on
  object names apply to it. Grants on the bucket or project work as before.
- The Node.js storage client's paths without `/storage/v1` are accepted.

### Changed

- A seed file with an unknown key, or an entry without its name, stops the start; it was ignored. Seeds
  are not held to `--iam enforce`, except their `requests`
  ([0093](docs/decisions/0093-seeds-and-module-tests.md)).
- IBM Event Streams: `topic_filter` matches whole names, with `*` as the wildcard, `partition_count`
  wins over `partitions`, and errors have the service's own format.
- `/_mcle/ready` and `mcle wait` report ready once the seed file and init scripts have finished; they
  did so as soon as the port was open. An init script must not wait for readiness itself.
- A function's timeout no longer counts the time its runtime takes to start, for up to 10 seconds.
- Writes to one service take turns, and an update that loses a race with a delete is answered with
  "not found" ([0088](docs/decisions/0088-simultaneous-changes.md)). Of two Google Cloud
  `setIamPolicy` calls with the same etag, only one succeeds.
- Azure: application gateways are validated as Microsoft's are; they were stored unchecked.
- IBM Cloud: a cluster with an `_openshift` version needs a Cloud Object Storage instance and two
  workers, and has no kubeconfig. `Writer`, `Editor` and `Operator` can no longer manage Event
  Streams topics.
- **With `MCLE_IAM=enforce`, AWS** calls that passed before can now be refused: a role's trust policy now has to allow `sts:AssumeRole`, with
  its conditions (MFA, `sts:ExternalId`). It was not judged before, so a caller with an identity
  policy could assume any role in the account. `GetSessionToken` with an access key needs no
  permission.
- **With `MCLE_IAM=enforce`, AWS**: `PutEvents` is judged per event bus; the queue URL of another account is judged
  against its owner; a resource policy that names an account grants that account's callers what their
  own policies allow; Lambda permissions are kept per version and alias.
- AWS: `RunInstances` refuses an unknown `KeyName`; API Gateway request validators are enforced, and
  `DeleteRestApi` is refused while a custom domain maps to the API; immutable ECR tags are enforced on
  `PutImage`; deleting a state machine version that an alias names is refused;
  an instance with `disableApiTermination`, a network ACL in use and a snapshot an image uses cannot be
  removed; new network ACLs carry the default deny entries;
  `DescribeAutoScalingInstances` reports the real lifecycle state. In Step Functions, `Assign`
  variable names are validated and `Output` in a JSONPath `Catch` is refused.
- Azure: leased and immutable blobs refuse writes, blob headers MCLE does not implement are refused
  instead of ignored, and the key and secret of a Key Vault certificate cannot be changed on their own.
- Azure: the object ids of applications and managed identities are version 4 UUIDs, as Entra's are.
  Saved state is upgraded when it is loaded; ids copied elsewhere no longer match. `Contributor`, `Key
  Vault Administrator` and five data roles now allow exactly what Microsoft's do, which for
  `Contributor` and the Storage data roles is less than before. Invalid budgets are refused,
  one without a `timePeriod` among them. `Storage Blob Data Contributor` no longer reads blob tags.
- Google Cloud: deleted and replaced Cloud Storage objects are kept for 7 days (soft delete), and
  holds and retention block deletes. Existing Logging sinks now deliver. Topics with a schema reject
  messages that do not match it. `images.get` and `images.list` return your own images.
- Oracle Cloud: archived objects must be restored before they are read, an unknown storage tier is
  refused, replication destinations are read-only, and retention rules block writes. `volume-family`
  in a policy grants its resource types.
- IBM Cloud: bucket protection and Object Lock default retention are enforced in Cloud Object Storage.
  A partitioned Cloudant database needs `partition:id` document ids, and a Cloud Logs query sees only the
  records of its own instance.
- IBM Cloud: VPC IKE and IPsec policies take the list-valued proposal fields that the current
  Terraform provider sends.
- The certificate directory holds a `ca.lock` file, and building MCLE needs Rust 1.90 or newer.
- IBM Cloud: creating a Kubernetes Service cluster needs a VPC, a subnet and at least one worker.
- `iam:ListPolicies` returns AWS managed policies too, as AWS does; pass `Scope=Local` for your own.
- Pausing or resuming an Azure SQL database that is not a data warehouse is refused.
- Google Cloud: `generateIdToken` returns `email` and `email_verified` only with `includeEmail`,
  and an ID token's (and `userinfo`'s) `sub` is the account's `uniqueId`, or a value derived from
  its email, instead of changing between calls.
- Google Cloud: the metadata server reports the same project number as Resource Manager.
- Google Cloud: a path that no service serves is reported as unrouted, not as a call to a Cloud
  Function or Cloud Run service. Those take requests only on their own hosts.
- Google Cloud: `/oauth2/v2/tokeninfo`, which Google's discovery-based clients call, is served
  ([0076](docs/decisions/0076-gcp-identity-claims.md)).

### Added

- **AWS IAM** (L2): SAML providers, server and signing certificates, SSH public keys and virtual
  MFA devices with a working TOTP check. `GetSessionToken` and `AssumeRole` take an MFA code.
  `aws:MultiFactorAuthPresent`, `aws:MultiFactorAuthAge` and the `Numeric*` condition operators are
  judged as on AWS. `DeleteUser` is refused while the user still has keys, policies, groups or
  devices.
- **DynamoDB global tables** (version 2019.11.21): `UpdateTable` adds and removes replicas, and a
  write in any region shows in all of them, with their streams. Terraform `replica` blocks work.
- **Amazon S3** bucket ABAC (L2): when enabled, the bucket's tags count as `aws:ResourceTag` and
  `s3:BucketTag`, and they are changed through S3 Control. Bucket metadata configurations (L1)
  are stored and validated; no tables are produced.
- **Amazon EventBridge** custom event buses (L2), with their own rules, permissions and tags,
  `EnableRule`, `DisableRule` and `ListRuleNamesByTarget`.
- **Amazon EC2** EBS volumes with attach, detach and modify, and imported key pairs (L2). Terminating
  an instance now keeps volumes that are not set to be deleted with it.
- **Amazon RDS and DAX** events are kept for 14 days by the emulator's clock, as on AWS.
- **`mcle run --proxy`**: your command gets the HTTPS proxy and a temporary CA, so SDKs and
  CLIs with their default endpoints reach MCLE. The reference apps run this way.
- **Recording scenarios** for Azure Key Vault, Google Secret Manager, OCI Notifications and IBM
  Resource Manager, next to the AWS ones.
- **Azure Key Vault**: updating a secret or key without naming a version changes the latest, as
  SDKs ask for it. It used to fail as not implemented.
- **`mcle record` and `mcle parity check`**: record the calls a command makes to your real cloud
  account, with secrets and identifiers removed, and compare the emulator's answers with them.
  See [Recording a real cloud](docs/record-and-parity.md). No operation is L3 yet.
- **AWS IAM** (L2): groups with their policies and members, tags, policy versions, renaming users,
  console password records, service-linked roles, account aliases, the password policy, the account
  summary, OIDC provider changes, and `SimulatePrincipalPolicy` and `SimulateCustomPolicy`. Group
  policies count under `--iam enforce`, and an inactive access key is refused. About 80 more AWS
  managed policies can be attached and looked up; their documents are approximations.
- **Amazon S3** (L2): analytics, inventory and intelligent tiering configurations (stored; no
  reports or tier changes), and `ListBuckets` by prefix, by region and in pages.
- **[Fidelity report](docs/fidelity.md)**: per service, how many operations work and what proves it.
- **BigQuery**: table IAM policies, cancelling and deleting jobs and the project's service
  account at L2; routines are stored (L1), and a dataset holding them needs `deleteContents`.
- **OCI Work Requests** (L2), read through the OCI SDK.
- **Cloud Monitoring dashboards** (L2): a display name and at most one layout are required,
  `patch` replaces the dashboard and fails with `ABORTED` on a stale etag, and `validateOnly`
  stores nothing.
- **Bigtable administration** (L2): app profiles (with a `default` one per instance, checked on
  data calls), backups with copy and restore, and cluster, table and IAM settings. Cluster and
  instance deletion are refused while backups remain.
- **Spanner administration** (L2): instances, databases, IAM policies and operations, plus
  backups, copies and restore of a database's schema, drop protection and list filters. Backups
  are refused while an engine holds rows. See
  [decision 0070](docs/decisions/0070-gcp-ibm-oci-depth.md).
- **Google Cloud IAM** (L2): disabling, deleting and restoring service accounts; disabling,
  enabling and uploading keys; deleting and restoring custom roles; and workload identity pools
  and providers that govern token exchange. See [Identity](docs/identity.md) and
  [decision 0070](docs/decisions/0070-gcp-ibm-oci-depth.md). Changed: pool and provider ids
  must be 4 to 32 characters, deleted pools, providers and roles are kept as the real service
  keeps them, and `roles.list` omits `includedPermissions` unless `view=FULL`.
- **Amazon RDS and DAX**: events, orderable instance options, snapshot and parameter group
  copies, restore from a snapshot (settings only, no data), cluster reboot and read replica
  promotion (L2).
- **Amazon ECS**: capacity providers, cluster settings updates and `ListClusters`, task
  definition families and deletion, and `UntagResource`. Tags now work on task definitions,
  services and capacity providers too (L2).
- **Azure virtual machines and managed disks** behave (L2), with no machine started: power
  states and instance view, disk attach and detach with `managedBy`, resize rules, delete
  options, checks on the interfaces, disks and images referred to, sizes, list by location
  and `attachDetachDataDisks`. Network interfaces and public IP addresses in use cannot be
  deleted. See [Virtual machines](docs/services/virtual-machines.md).
- **Azure Load Balancer** behaves (L2), with no traffic forwarded: references between children
  and to public IPs and subnets are checked, back references are filled in, rules that clash
  are refused and `If-Match` is honoured. See [networking](docs/services/networking.md).
- **Azure SQL database policies** (retention, geo-backup, security alerts, encryption) are
  checked against their limits and their database (L2), short-term retention sets
  `earliestRestoreDate`, and the 2014 encryption API's `status` is served.
- Azure subscription-wide lists of generic resource types (`list_all`) are L2.
- **Reference apps**: one application per cloud under `examples/reference-app`, provisioned by
  Terraform and run in CI under `--iam enforce --strict=L2`. See
  [Reference apps](docs/reference-apps.md) and
  [decision 0068](docs/decisions/0068-reference-apps.md). They added:
  - Azure Resource Manager queues and tables of a storage account; the built-in App
    Configuration Data, Storage Queue Data and Storage Table Data roles.
  - OCI Notifications invokes function subscribers; `target.loggroup.id` and
    `target.nosql-table.name` in OCI policy conditions.
  - An IBM Event Notifications webhook to a Code Engine function URL invokes the function;
    Cloudant and Cloud Monitoring are in the IBM global catalog.
  - The `cloudwatch:namespace` condition key.
- **Amazon OpenSearch Service**: domains, access policies, tags and versions; with
  `--sidecars` or `MCLE_EXTERNAL_OPENSEARCH_URL` each domain's endpoint reaches a real
  OpenSearch through MCLE, judged under `--iam enforce`. See
  [Databases](docs/services/databases.md) and
  [decision 0067](docs/decisions/0067-engine-databases.md).
- **Elasticsearch versions run OpenSearch**: Amazon `Elasticsearch_x.y` domains and IBM Cloud
  Databases for Elasticsearch get OpenSearch 2.19.9 behind `--sidecars`, and the log warns that
  it stands in for Elasticsearch.
- **Azure Database for MySQL Flexible Server**: servers, databases, firewall rules,
  configurations and start, stop and restart, on a real MySQL behind `--sidecars`.
- Database containers get their environment, passwords included, from a private file, no longer
  from the container CLI's command line.
- **Amazon MemoryDB**: clusters, subnet and parameter groups, ACLs and users, with a Valkey node
  in cluster mode per cluster behind `--sidecars` whose logins are the cluster's ACL.
- **OCI Search with OpenSearch**: clusters, versions and work requests, with a real OpenSearch
  behind `--sidecars`.
- **Azure Functions host** (RFC 0009, with `--sidecars`): Java, .NET, PowerShell and
  custom-handler apps run in a host image you name in `MCLE_RUNTIME_IMAGE_AZURE_<WORKER>`. Not
  yet run with a real image. See [Functions](docs/services/functions.md).
- **Kubernetes** (RFC 0009, opt-in with `--sidecars` and `--kubernetes`): each EKS, AKS, GKE,
  OKE and IBM Cloud Kubernetes Service cluster runs a real k3s, with that cloud's way of getting
  credentials and tokens. **This runs privileged containers**; without the flag nothing changes.
  IBM Cloud Kubernetes Service is a new service. New IAM roles `roles/container.*` for Google.
  See [Kubernetes](docs/services/kubernetes.md) and
  [decision 0066](docs/decisions/0066-kubernetes.md).
- **Container workloads** (RFC 0009, opt-in with `--sidecars`): Amazon ECS tasks and services
  (`awslogs`, task role credentials, `iam:PassRole`, ALB target groups), Cloud Run services and
  jobs, Azure Container Apps, IBM Code Engine apps and job runs, and two new services, Azure
  Container Instances and OCI Container Instances. Apps and services answer on their own
  hostnames. Privileged settings and host access are refused. Tested on Docker on Linux. Without `--sidecars`, `RunTask` and creating a service that must run now
  fail with `501` naming the flag, and ECS `CreateService` and Cloud Run jobs are new. See
  [Containers](docs/services/containers.md) and
  [decision 0065](docs/decisions/0065-container-workloads.md).
- **Bigtable**, **Spanner** and **BigQuery queries**: MCLE keeps instances, tables, databases
  and datasets itself and forwards rows and queries to their emulators, started with
  `--sidecars` or named by `MCLE_EXTERNAL_BIGTABLE_URL`, `..._SPANNER_URL` or
  `..._BIGQUERY_URL`. `mcle env` sets the three `*_EMULATOR_HOST` variables. The Bigtable
  sidecar is Google's Cloud CLI emulators image, under Google's terms. See
  [Databases](docs/services/databases.md#bigtable-spanner-and-bigquery) and
  [decision 0063](docs/decisions/0063-google-data-engines.md).
- **Functions in containers** (RFC 0009, opt-in with `--sidecars`): Lambda and OCI image
  functions run, pulled from MCLE's registry for ECR and OCIR names, with dropped capabilities,
  resource limits and no internet access. Lambda zip runtimes the host cannot run use AWS's
  Lambda base images (`MCLE_RUNTIME_IMAGES=none` turns them off) or images you name
  (`MCLE_RUNTIME_IMAGE_<RUNTIME>`). Tested on Docker on Linux. Without `--sidecars`, invoking a Lambda image function now fails
  with `501` naming the flag, and so does an OCI image pushed to MCLE's registry. See
  [Functions](docs/services/functions.md#containers) and
  [decision 0064](docs/decisions/0064-function-containers.md).
- **API Gateway WebSocket APIs** (RFC 0015): `$connect`, `$disconnect`, `$default` and custom
  routes, route responses, `AWS_IAM` and Lambda authorizers on `$connect`, and the
  `apigatewaymanagementapi` service. See
  [Networking](docs/services/networking.md) and
  [decision 0061](docs/decisions/0061-websocket-upgrades.md).
- MCLE logs a licence warning before it starts a SQL Server container.
- **IBM Cloud Databases** (23 operations), **App Configuration** administration (28 operations)
  and the COS resource configuration's `get_bucket_config` are L2, tested with IBM's Go SDKs.
  Bucket object and byte counts, previously zero, are now reported, and MongoDB, Elasticsearch,
  etcd and RabbitMQ deployments answer with their own connection strings. See
  [decision 0062](docs/decisions/0062-ibm-test-clients.md).
- **Cloud Storage over gRPC**: `google.storage.v2.Storage`, sharing state, IAM, faults,
  notifications and coverage with the JSON API, including resumable and bidirectional streams.
  `mcle env` sets `STORAGE_EMULATOR_HOST_GRPC` for the Go client. See
  [decision 0057](docs/decisions/0057-storage-grpc.md).
- **Test libraries for Java, .NET and Node.js** (`integrations/java`, `dotnet`, `node`): a
  JUnit 5 extension, an xUnit fixture, and Jest, Vitest and `node:test` hooks, with sandboxes,
  inspection, faults, the clock and `assertNoGaps`, and Testcontainers support in separate
  packages. Not published yet; see [Test libraries](docs/test-libraries.md).
- Azure Blob storage: **Create Container**, Delete Container, Get Container Properties and Set
  Container Metadata on the data plane.
- **Amazon Cognito user pools** (RFC 0010): pools, app clients, groups and admin operations;
  sign-up and confirmation with codes captured in the mailbox; password, SRP, refresh and TOTP
  sign-in; Lambda triggers; the `/oauth2/*`, `/login` and JWKS endpoints. Tokens are RS256 and
  work with API Gateway JWT authorizers. See
  [User sign-up and sign-in](docs/services/user-identity.md).
- **Amazon Cognito identity pools**: guest and signed-in identities that receive working
  temporary credentials for the pool's roles.
- **Identity Platform / Firebase Authentication**: email/password and anonymous accounts, the
  Admin SDK's user management, and the Auth emulator's routes, so
  `FIREBASE_AUTH_EMULATOR_HOST` works. ID tokens are signed.
- **Entra app registrations** through Microsoft Graph: applications and secrets, service
  principals, app roles, users and groups; authorization code with PKCE, device code and
  `userinfo`. Registered applications are held to their registration; other client ids behave
  as before.
- **Model APIs** (RFC 0014): a deterministic stub, scripted replies
  (`/_mcle/ai/rules`, or `ai.rules` in a seed file) and captured requests (`/_mcle/ai/calls`).
  No model runs in MCLE. Stubbed calls show as `ok (stub)` in the coverage report. See
  [Model APIs](docs/services/ai.md).
- **Amazon Bedrock** at L2: `Converse`, `InvokeModel` and their streams, `CountTokens`, and the
  foundation model and inference profile lists.
- **Azure OpenAI** data plane at L2: chat completions and embeddings, with and without
  streaming, over the deployments of Cognitive Services accounts. New built-in role
  `Cognitive Services OpenAI User`.
- **Vertex AI** publisher models at L2: `generateContent`, `streamGenerateContent`,
  `countTokens` and `predict` for embeddings. New roles `roles/aiplatform.user` and `admin`.
- **OCI Generative AI** inference at L2: `Chat` and `EmbedText`.
- **IBM watsonx.ai** inference at L1: chat, text generation, embeddings and the model list.
- `MCLE_AI_URL` sends model calls to a local OpenAI-compatible server, on loopback unless
  `MCLE_AI_ALLOW_REMOTE=1`.
- **EventBridge Scheduler** ([event connectors](docs/services/connectors.md)): schedules and
  groups that fire on the MCLE clock, with retries, dead-letter queues and universal targets.
- **EventBridge Pipes**: SQS, Kinesis and DynamoDB Streams sources with filtering, enrichment,
  input templates and dead-lettering.
- **EventBridge connections and API destinations**, called by rules and pipes. Requests only go
  to loopback addresses and MCLE's own endpoints.
- **Data Firehose**: direct put and Kinesis sources to S3, buffered by size and time on the MCLE
  clock, with timestamp prefixes, a Lambda transform, error output and GZIP.
- **Google Eventarc** triggers from Pub/Sub and Cloud Storage to Cloud Functions, delivering
  CloudEvents as the trigger's service account.
- **Amazon MSK** (`kafka`) control plane whose bootstrap brokers are MCLE's Kafka listener.
- **Resource Groups Tagging API** over the tags the services keep.
- **Untagging** for DynamoDB tables, EventBridge rules, log groups, SNS topics and SQS queues,
  and tagging and untagging for Secrets Manager. Under `--iam enforce`, SNS tag operations are
  judged on the topic.
- An operation can declare several permissions, each judged on its own (RFC 0018). See
  [Permissions per operation](docs/permissions.md). `/_mcle/iam/explain` lists the further checks
  under `also`.

### Changed

- IBM COS `list_buckets_extended` honours `prefix`, `marker` and `max-keys`; bucket lists are sorted
  by name.
- OCI buckets check `If-Match`, names and paging, and return approximate counts; renaming and the
  public, archive and auto-tiering settings are refused. Vault secret lists filter and page.
- Secret Manager secrets now expire at `expireTime`/`ttl`; `replication` is refused for regional
  secrets; `rotation`, `topics`, list filters and a patch without
  `updateMask` are refused instead of ignored.
- Azure SQL databases now need an existing server, keep their `databaseId` across updates, and
  refuse `createMode` and `elasticPoolId`.
- Azure resource and resource group lists honour `$filter` (`eq` terms on name, location, resource
  type, group and tags) and `$top`; other filters are refused instead of ignored.
- Azure Queue and Table service properties and stored access policies are now kept (up to five
  policies) instead of being ignored.
- SNS topics behave as in AWS: creating one again returns it (or fails if its attributes or
  tags differ), names are validated, deleting a missing topic succeeds, `ListTopics` pages at
  100 and subscription counts are real. Secrets Manager rejects a malformed resource policy and
  `GetResourcePolicy` returns the secret's ARN and name.
- `POST /_mcle/clock/advance` with a non-zero `ms` now answers `409` when the instance uses the
  real clock, instead of `200` without advancing. `{"ms": 0}` still reads the time.
- Azure access tokens and Google ID tokens are now RS256-signed (they were `alg: none`). Claims
  are unchanged. Entra serves the keys at `/{tenant}/discovery/v2.0/keys`; Google's are at
  `/oauth2/v3/certs`. Keys are generated on first use and do not survive a restart.

These are stricter under `--iam enforce`:

- Cloud Storage `objects.copy`, `rewrite` and `compose` are judged on the destination object's
  name and need `storage.objects.create` there and `storage.objects.get` on each source. They
  were judged on the project, and reading the source was not checked.
- `iam:PassRole` is checked for roles nested in a request: ECS `RunTask` and `StartTask`
  overrides, EventBridge `PutTargets`, EC2 instance profiles (`RunInstances`, launch templates,
  profile associations) and the roles named by AppConfig monitors, Auto Scaling lifecycle hooks,
  EKS, RDS, S3 replication, SES, SNS and WAF. What is still unchecked is listed in
  [decision 0053](docs/decisions/0053-declared-permissions.md).
- A role given to a service or named to `sts:AssumeRole` is that role ARN only. A role of the
  same name at another path, existing or created later, is refused.
- `CopyObject` and `UploadPartCopy` need `s3:GetObject` on the source named in the request,
  where any `s3:GetObject` on every object used to do, and no longer refuse a grant that covers
  only the source.
- DynamoDB batch and transaction operations are judged on the tables they name, so a grant on
  those tables is enough.
- A DynamoDB item operation refuses a table ARN with anything behind the table's name.

### Fixed

- Simultaneous changes to one resource no longer overwrite each other, on all five clouds.
- AWS: `TagResource` in KMS and ECR adds to the tags a resource has. It replaced them.
- Amazon EC2: changes made at the same time, as Terraform makes them, no longer overwrite each other. A
  route table could lose an association, and a VPC could get default resources twice and then not be
  deletable.
- Google Cloud: a project looked up by its number returns its id, and service account keys return
  `publicKeyData` as `publicKeyType` asks.
- Azure: provider paths at tenant scope no longer reach Blob storage.
- Two instances starting at once could create a certificate that did not match its key.
- An Azure MySQL or PostgreSQL server loaded from a snapshot gets its container when its password is
  set again.
- Cloud Run and Cloud Functions receive `HEAD` and `OPTIONS` requests.
- S3 objects report their encryption: `AES256`, or what the request or the bucket asks for.
  `HeadBucket` returns the bucket's region.
- Index, time-to-live and backup changes made to one DynamoDB table at the same time no longer
  undo each other.
- IAM OIDC providers return their URL without `https://`, as AWS does.
- SNS topics report their `Owner`, and DynamoDB tables and indexes the warm throughput their
  capacity gives them.
- Deleting an Azure virtual machine together with its network interface frees the interface's
  public IP address.
- Cloud Monitoring's alignment periods end at the requested end time. They were aligned to the
  clock, so one period could be split in two.
- IBM Event Notifications topics list their subscriptions with every field. The Terraform provider
  crashed on the missing ones.
- AWS Lambda functions run with their execution role's credentials.
- Gaps found by the reference apps under `--iam enforce` and `--strict=L2`, on Google Cloud
  (Cloud Storage service agent, Parameter Manager names, project numbers in IAM, `userinfo`),
  Azure (managed identity principal ids, deployments and vault requests that hung or were
  denied, endless Terraform plan differences), OCI (`use` of logs, metrics and NoSQL rows) and
  IBM (database name on your own server, the `ingest.prws` Monitoring host).
- Firehose: descriptions return the `CustomTimeZone` that was sent, so Terraform's AWS provider 5.x no longer
  plans the same change every time.
- CloudFormation: a stack update started just as the previous operation finished could run twice, and a
  cancelled one could then leave a new resource behind.
- Zip files MCLE writes (CloudFormation inline code) now carry correct checksums.
- The Google metadata server answers `universe/universe-domain`, which older `google-auth` versions
  need before a BigQuery call.
- **Container registry**: `docker push` and `docker pull` failed over HTTPS, which Docker tries
  first: the token address had no port over HTTP/2, and used a certificate Docker rejects there.
- **IBM Cloud Databases** validates requests as the service does: database user passwords need
  at least 15 characters with a letter and a number, and default scaling groups moved to
  `/v5/ibm/deployables/{type}/groups`.
- IBM IAM policies naming a `databases-for-…` service, a deployment addressed by CRN, one App
  Configuration property or a toggled feature now apply, and Viewer and Reader grant `get_…` and
  `list_…` actions such as reading a bucket's configuration.
- Several embedded instances in one process (`mcle-embed`) no longer share function invocation
  history, warm workers, function URL and trigger targets, or database sidecars (RFC 0016).
  Stopping an instance stops its workers, removes its sidecar containers and frees its memory.
- `mcle stop` no longer needs the `kill` command, so it works in minimal images.
- Stopping MCLE waits for containers it is already removing. One could be left running, with its
  network, when a workload was deleted just before.
- Deleting an Azure blob container, storage account or resource group through the control plane
  now deletes its blobs, which used to reappear in a container of the same name.
- SNS answers `AuthorizationError`, not `AccessDenied`, when IAM denies a request.
- Azure Event Grid: putting an existing topic or event subscription again answers 201, which the
  SDKs require.
- Cloud Storage `buckets.delete` honours `ifMetagenerationMatch` and `ifMetagenerationNotMatch`.
- Unsigned Google requests under `/v1/organizations` and `/v1/folders` (and their `v2`, `v3`
  forms) are no longer treated as S3 requests.
- Under `--iam enforce`, the SES v1 template operations now need `Resource: "*"`, as in AWS,
  including `GetTemplate`, `DeleteTemplate` and `TestRenderTemplate`.
- Event Grid topic names are unique per region: a second topic of the same name in a region is
  refused, and publishing reaches the topic of the region in the host name.
- Azure name availability checks now answer for SQL servers, Redis, Service Bus, PostgreSQL
  flexible servers and API Management.
- ECR `DescribeRepositories` now honours `repositoryNames` and returns
  `RepositoryNotFoundException` for an unknown one.
- A Lambda SQS event source mapping now reads its queue as the function's execution role instead
  of anonymously, so `--iam enforce` applies to it. `LastProcessingResult` reports a failure.
- AWS tag calls made with the ARN of another region or account now fail as not found instead of
  changing the local resource of the same name.
- Request logs, explain output and fault rules see the resource of an operation that hands over a
  role, not a `passing …` string.
- An S3 key holding `|` is judged as that key.
- Google Cloud REST requests with a gzip body are accepted. The Google clients for Java compress
  JSON bodies and Cloud Storage uploads, so they could not create a bucket.
- Google Cloud REST honours `X-HTTP-Method-Override`, which the Java clients use to send `PATCH`.
- An explicit deny in a permissions boundary or session policy applies where no identity policy
  allows the action.
- Passing another account's role is refused.
- A `CancelUpdateStack` (or ARM deployment cancel) arriving while the stack was writing its state
  could be lost, or leave a resource behind after the rollback.
- A stack or deployment restored from a state export taken while a resource was being made could
  fail with "already exists" and roll back.

## [0.2.0] - 2026-12-24

### Added

- **CloudFormation** (RFC 0013): stacks, change sets, rollback, exports and `RoleARN` with
  `iam:PassRole`, for JSON and YAML templates of the
  [listed resource types](docs/services/cloudformation.md). Every resource is made through the
  service's own operations. IAM gains `UpdateAssumeRolePolicy`.
- **ARM template deployments** (RFC 0013) at resource group scope, with `Complete` mode,
  nested deployments, validate and what-if, for the
  [listed resource types](docs/services/arm-deployments.md).
- **Internal calls** (RFC 0012): a call one service makes to another from inside MCLE passes
  IAM, faults, strict mode and the request log like a client's, and the coverage report names
  its origin in `via`.
- **Homebrew:** `brew install sangmeshcp/mcle/mcle` on macOS and Linux.
- **Go modules:** each stable release is tagged so `go get` works for the test helpers.
- **Persistence:** `mcle start --state-dir DIR` (`MCLE_STATE_DIR`) keeps state across
  restarts and crashes, and `mcle state save|load|list <name>` manages named snapshots. See
  [Persistence](docs/configuration.md#persistence).
- **Resuming after a restore** (RFC 0017): loading state restarts Lambda event source mapping
  pollers, Cloud Tasks dispatch and unfinished push deliveries (Pub/Sub, SNS, Event Grid, OCI
  Notifications, IBM Event Notifications) without waiting for a request. Push deliveries are
  now part of the saved state.
- **Mail engine** (RFC 0011): `GET /_mcle/mailbox` (filters `channel`, `to`, `from`, `since`),
  `DELETE /_mcle/mailbox` and `mcle inspect mailbox` show the email and SMS your code sent, per
  sandbox. Nothing is ever delivered: MCLE has no SMTP client and opens no connection for mail.
- **Amazon SES** (v1 and v2) at L2: identities, `SendEmail`, `SendRawEmail`, templates, the
  suppression list, the mailbox simulator, and configuration sets whose SNS or EventBridge
  destinations receive send, delivery, bounce and complaint events.
- **Azure Communication Services Email** and **OCI Email Delivery** at L2: resources, senders and
  sending through the official SDKs, with captured messages in the mailbox. See
  [Email and SMS](docs/services/mail.md).
- **SNS SMS** at L2: `Publish` to a phone number or an `sms` subscription, SMS attributes and the
  opt-out operations. Text messages are captured in the mailbox.
- **gRPC for Google Cloud** (RFC 0008), on the same port as REST, with and without TLS. Served:
  Secret Manager, and Pub/Sub including `StreamingPull`, so the default Python client works with
  `PUBSUB_EMULATOR_HOST`, and Firestore including `Listen` and `Write`, so `on_snapshot` works with
  `FIRESTORE_EMULATOR_HOST`; Datastore with `DATASTORE_EMULATOR_HOST`; and Cloud KMS, Cloud Tasks,
  Logging, Monitoring and Trace with a channel to the emulator. `mcle env` now sets both
  variables. It shares state, IAM, faults, sandboxes and `--strict` with the REST API.
  Other gRPC methods still answer `UNIMPLEMENTED`.
- **AWS Step Functions** (RFC 0012): Standard and Express state machines in JSONPath with
  intrinsic functions, variables, Parallel and Map, retries, timeouts, heartbeats, activities,
  callback tokens, versions and execution history. Tasks call Lambda, SQS, SNS, DynamoDB,
  EventBridge, nested executions and a set of `aws-sdk:` operations as the state machine's
  role. Waits follow MCLE's clock. JSONata and distributed Map are rejected. SDK clients need
  `inject_host_prefix=False` (or equivalent) for `StartSyncExecution`.
- **Google Workflows and Executions** (RFC 0012): deploy YAML or JSON sources and run them:
  steps, subworkflows, `switch`, `for`, `parallel`, `try`/`retry`/`except`, expressions and a
  part of the standard library, `http.*` calls to Google APIs, functions and loopback, and
  connectors for Pub/Sub, Cloud Storage, Secret Manager, Firestore and Workflow Executions, as
  the workflow's service account. `sys.sleep` follows MCLE's clock. Callbacks are not
  supported yet, and the `roles/workflows.*` roles are now known to IAM.
- **Test libraries**, installed from the repository: a pytest plugin (`integrations/python`), a
  Go package (`integrations/go/mcletest`) and `mcle-embed`, which runs the emulator inside a
  Rust test. Their `assert_no_gaps` fails a test whose code called something MCLE does not
  emulate. See [Test libraries](docs/test-libraries.md).
- **Background instances:** `mcle start -d` (with `--name`), `stop`, `status`, `logs` and
  `exec -- <cmd>`, which runs any command with the client settings of a running instance.
- `mcle services` lists the fidelity level of each operation, and `mcle doctor` checks ports,
  proxy settings, certificate trust, the clock and optional tools.
- **Management API:** `GET /_mcle/requests` (recent calls, without bodies or credentials),
  `POST /_mcle/seed`, `POST /_mcle/reset?init=1`, `GET /_mcle/mailbox` (empty for now) and
  `mcle inspect requests|mailbox`.
- `GET /_mcle/messages` and `/_mcle/invocations`, and `mcle inspect messages|invocations`:
  read queue and stream contents without consuming them, and function calls with their
  payloads and results, with credentials redacted (RFC 0007). `service.toml` accepts an
  optional `known_gaps` list.
- **Install script:** `install.sh` installs a release binary after checking it against
  `SHA256SUMS`.
- **CI and deployment connectors:** the `setup-mcle` GitHub action, GitLab CI templates,
  CircleCI orb source, a Buildkite plugin, Docker Compose files and a Helm chart.
- **`--compat localstack`** (off by default): `mcle start` listens on 4566 and serves
  `/_localstack/health`. AWS virtual-hosted buckets, Lambda function URLs and API Gateway
  invoke URLs also work under `*.localhost.localstack.cloud`.
- **`coverage/coverage.json`, `llms.txt` and a known-gaps page**, generated by
  `cargo xtask status` and published on the documentation site.
- **Guides** for migrating from LocalStack and for coding agents, and runnable examples in
  `examples/` (Python for all five clouds; Go and Node.js for AWS, Azure and Google Cloud),
  run in CI under `--strict=L2`.
- **AWS API Gateway HTTP APIs** (`apigatewayv2`): APIs, routes, integrations, stages,
  deployments, authorizers and tags, served on `<api-id>.execute-api.<region>.amazonaws.com`
  and `<api-id>.execute-api.localhost`. Lambda proxy (payload 1.0 and 2.0) and HTTP proxy
  integrations, CORS, stage variables, JWT and Lambda authorizers. HTTP proxy integrations
  reach only loopback addresses and MCLE itself.
- **AWS API Gateway REST APIs** (`apigateway`): resources, methods, integrations and their
  responses, deployments, stages, authorizers, API keys, usage plans and tags. Lambda proxy,
  HTTP proxy and `MOCK` integrations, and Lambda `TOKEN` and `REQUEST` authorizers.
- **Documentation site** at <https://sangmeshcp.github.io/MCLE/>, built from `docs/` and
  deployed to GitHub Pages. Service guides moved into a new Services section, with an
  overview of the data planes on each cloud.
- **AWS Terraform coverage:** more resource and data source types pass plan, apply,
  refresh and destroy against the emulator. They are:
  - S3 bucket ACLs (canned, header and body grants) and metrics configurations.
  - The `aws_subnets` and `aws_availability_zones` data sources.
  - ElastiCache subnet groups, parameter groups, users and user groups.
  - RDS instances, subnet groups and parameter groups.
  - IAM user policies, exclusive role policy attachments and Secrets Manager secret policies.
  - EKS access entries, access policy associations and add-ons.
  - SQS redrive policies, Lambda event invoke configs and ECR lifecycle policies.
  - Transit gateway VPC attachments, CloudWatch Logs delivery sources, destinations and
    deliveries, and CloudFront key value stores.
- **DynamoDB Accelerator (DAX):** subnet groups, parameter groups, clusters with replica
  nodes, and tags at L1.
- **Azure and Google Terraform coverage:** these resource types now pass plan, apply,
  refresh and destroy:
  - Azure: Cognitive Services accounts and deployments, Application Insights workbooks, Log
    Analytics saved searches, consumption budgets, and API Management services and named
    values.
  - Google: `google_project_iam_audit_config`, `google_project_iam_custom_role`, Monitoring
    notification channels and dashboards, and logging metrics.
  - Deleted Cognitive Services accounts and API Management services stay soft-deleted until
    they are purged, as in Azure. Terraform purges them on destroy.

### Changed

- The Go Testcontainers module moves to Testcontainers 0.45, which drops dependencies with known
  vulnerabilities. It needs Go 1.26 or newer; `mcletest` itself still needs only Go 1.22.
- Building from source needs Rust 1.90 or newer; the declared 1.80 was already too old for the
  dependencies.
- Importing a snapshot moves the ID generator forward, so later IDs cannot repeat ones the
  snapshot holds. Exported snapshots carry an extra `host` field, which older releases ignore.
- `mcle state export`, `mcle tf --state` and run artifacts write `state.json` readable only by
  its owner.
- **A service MCLE does not have now says so** (RFC 0006). A call signed for, or addressed to,
  an unmodelled service (for example `scheduler`, classic `elb` or
  `managedkafka.googleapis.com`) returns a native not-implemented error and is reported as L0,
  instead of being answered by a similar service. `--strict` now fails such runs.
- **A call that fails as not implemented counts as L0**, whatever level its operation declares,
  so `--strict` fails on rejected options. Injected faults are not counted.
- **ARM template deployments** that MCLE cannot carry out now fail; they used to report
  success and create nothing.
- **A 12-digit AWS access key id selects that account.**
- The kafka-python floor moves from 2.0.3 to 2.3.2, the first release without two
  denial-of-service advisories (unbounded SCRAM iteration count, unvalidated frame length).

### Fixed

- A Lambda event source mapping restored into an instance on another port (`--port 0`) invokes
  its function with that instance's `AWS_ENDPOINT_URL`, not the old one.
- Stack operations (CloudFormation, ARM deployments) and workflow executions carry on by themselves
  after a restart or a state import, and calls still in flight for the replaced state are dropped.
- Azure `--iam enforce`: sending email is judged on the communication service the host names, so a
  role assigned on that service allows it; it was judged on the subscription.
- AWS `--iam enforce`: Step Functions `CreateStateMachine` and `UpdateStateMachine` need
  `iam:PassRole` for their role, as CloudFormation stack operations with a `RoleARN` do; an
  `iam:PassedToService` condition sees the service the role is passed to. `sqs:GetQueueUrl` is
  judged on the queue (a role granted one queue was refused it), and an SES sender written as
  `Name <address>` on the address.
- Azure paths that start with `//subscriptions/`, as Terraform sends when it deletes what a
  template deployment made, are routed.
- Lambda: concurrent changes to one function's aliases, versions, permissions and tags no
  longer overwrite each other.
- IAM: concurrent changes to one role's or user's policies no longer overwrite each other.
- **A request can no longer crash the emulator by nesting too deeply.** Deeply nested or very
  long expressions, filters, queries and documents are refused with the service's validation
  error, at the cloud's documented limits where it has them.
- A few bytes claiming a huge Kafka array, record or header count no longer stop the emulator:
  every request is checked against its own size before it is decoded (`kafka-protocol` 0.19).
- Function packages are limited by what they unpack to (Lambda 250 MB, Cloud Functions 500 MB,
  Azure 1 GB, others 250 MB; 50,000 files), so a small archive cannot fill memory or disk.
- AMQP frames that claim more bytes, items or values than they could hold close the connection.
- Functions started at the same moment no longer fail with `Runtime.ExitError` or
  `InvalidZipFileException` because one start was still writing files another was reading.
- A form-encoded AWS request with a very large list index (`Tags.member.4000000000.Key`) no longer
  exhausts memory and stops the emulator. Anyone who could reach the port could send one.
- Datastore allocated IDs, Cloudant sequence numbers and OCI NoSQL row versions are no longer
  reissued after state is imported, and scheduled Service Bus messages can still be cancelled.
- Azure: a globally unique name (storage account, Key Vault, Cosmos DB, namespaces and other types
  with a public DNS name) can no longer be created twice in one sandbox. Templates or tests that
  reused one across resource groups or subscriptions now get the conflict Azure would return.
  Storage checkNameAvailability no longer counts a Cosmos account's name as taken.
- IAM condition time methods on GCP (`request.time.getHours(…)` and the rest) honour a fixed-offset
  argument; it was ignored and UTC used. A named zone such as `Europe/Berlin` now leaves the
  condition unknown (never allows, keeps a deny) rather than being read as UTC.
- OCI `Deny` statements are enforced; they were stored and ignored. Policy statements that do not
  parse are now refused with `InvalidParameter`, and `any-group`, several groups in one statement,
  identity-domain names and `{PERMISSION, …}` lists are understood.
- A gRPC message nesting `google.protobuf.Any` inside itself could overflow the stack and end the
  process; unpacked `Any`s now count towards the same 100-level limit as other messages.
- A name or id that two resources hold no longer borrows one of their grants: IBM ids unique only
  within an instance, Azure data-plane account names, OCI bucket names across namespaces, and AWS
  secret names and KMS aliases across regions.
- A GCP deny rule whose condition MCLE cannot evaluate now applies, and an allow binding with one
  grants nothing. An IBM context-based restriction context naming anything besides a network zone
  admits no request.
- IAM wildcard matching takes time linear in pattern times value (it was exponential on patterns
  with many stars), and a `*` in the matched value no longer uses up the pattern's `*`.
- **AWS `iam:PassRole` is now checked** where a role is handed to a service (Lambda, API Gateway,
  ECS, EKS, EventBridge rules, CloudWatch Logs, RDS monitoring and more), on the role's ARN and
  with `iam:PassedToService`. DynamoDB transactions need the item actions AWS needs, and
  `kms:ReEncrypt` needs `ReEncryptFrom` and `ReEncryptTo`. Request logs show such requests'
  resource as `passing <service> <role> for <resource>`.
- **OCI compartment grants now work on the resources in them.** Under `--iam enforce` reads of a
  VCN, stream, object and most other resources were judged in the tenancy. A resource is now judged
  in its own compartment, a policy reaches only the compartment it is attached to and below (and
  keeps that attachment: policies are no longer all moved to the tenancy), and `target.stream.id`
  and similar conditions are evaluated. Resources in logs and errors are named by their whole path
  (`namespace/bucket/object`).
- **Azure role assignments at one resource now work.** Under `--iam enforce` an assignment on a
  vault, storage account, namespace, database account and most other resources never matched.
  Management operations are judged on their ARM ID and data-plane ones on the account their host
  names. A role condition MCLE cannot judge stays unjudged under `NOT`, instead of becoming true.
- **AWS grants and denies on one resource now mean that resource.** Under `--iam enforce` a grant
  on one CloudWatch Logs log group allowed the others, and grants on DynamoDB tables, secrets,
  Kinesis streams, ECR repositories and many other resources never matched. Every L2 operation
  whose resource AWS names by ARN is now judged on that ARN, and a resource MCLE cannot tell
  needs `Resource: "*"`. **Actions** now carry AWS's names: `cloudwatch:` (was `monitoring:`),
  `appconfig:` for AppConfig Data, `lambda:InvokeFunction`, `sqs:SendMessage` and `sns:Publish`
  for their batch forms, and S3's (`s3:ListBucket` for listing, `s3:PutObject` for multipart
  uploads, and so on). A condition MCLE cannot judge no longer lets a `Deny` be skipped.
- **IBM Cloud policies scoped to one resource no longer reach the others.** Under `--iam enforce`
  `serviceInstance`, `resourceType`, `resource`, `region` and `resourceGroupId` are now checked;
  only `accountId` and `serviceName` were. A policy with an attribute, operator, tag or time
  condition MCLE cannot judge grants nothing and `/_mcle/iam/explain` names it, and Editor and
  Operator no longer write access policies. Context-based restriction rules naming an instance or
  bucket now apply to it. App Configuration, Event Notifications, DNS Services, Code Engine and
  Databases resources are now shown as paths (`instances/{guid}/environments/{id}`): update fault
  rules that named a bare id (`docs/decisions/0051-resource-scoped-access.md`).
- **Creating a Monitoring dashboard keeps a supplied `name`** instead of generating one.
- **GCP custom roles grant their `includedPermissions`** under `--iam enforce`, until disabled or
  deleted, and only inside their sandbox (a project's role only inside that project).
  Organization roles (`organizations.roles`) are now served. Roles created by an earlier run of
  persisted state grant nothing until patched.
- **GCP roles granted on a resource now work** under `--iam enforce`, and do not reach its
  siblings. Requests are judged on full resource names (`projects/p/subscriptions/s`, not `s`),
  and create and list calls on the parent. Bucket grants and project grants on buckets apply.
  The new names are what the request log, `/_mcle/iam/explain`, `resource.name` conditions and
  fault rules see, so **a fault rule with `"resource": "s"` must become the full name or a
  pattern such as `"*/subscriptions/s"`**. Copying or rewriting an object still needs a role on
  the project. Invoking a function through its `cloudfunctions.net` URL needs a role on the
  project; its `run.app` URL also accepts one on the function or service.
- **GCP permission names.** Operations now check Google's permissions rather than names derived
  from REST methods, so under `--iam enforce` predefined roles work: `roles/pubsub.subscriber`
  can pull, `roles/cloudkms.cryptoKeyEncrypter` can encrypt, `roles/datastore.viewer` can read
  Firestore documents. `testIamPermissions` needs no permission, more predefined roles are
  modelled, and a denial explains when a bound role is not modelled
  (`docs/decisions/0050-gcp-permission-names.md`).
- Unrouted requests from AWS query and CBOR clients get an error in their own format.
- gRPC requests get `grpc-status: 12` (UNIMPLEMENTED) and an L0 report entry, instead of HTTP
  400.
- Lambda warm workers are kept per sandbox. Two sandboxes with a function of the same name
  could share one, and deleting it in one stopped the other's.
- Lambda warm workers are reused between invocations. A new log stream name on every call had
  replaced the worker each time.
- Spec sync no longer fails on the Cosmos excerpt: `tracks` names the repository, and `xtask`
  rejects URLs that point into a subtree.
- **Kafka**: Metadata returns the authorized operations bitfield when a client asks for it.
  kafka-python 2.3 failed to list topics before.

### Known limits

- `iam:PassRole` is not checked for roles nested in a request, as in `ecs:RunTask` overrides,
  `ec2:RunInstances` instance profiles and `events:PutTargets` (RFC 0018).
- Service Bus and Event Hubs over AMQP are not checked against Azure role assignments.
- Resource and permission names used by `--iam enforce` follow the clouds' documentation and have
  not been compared with live accounts.
- GCP conditions cannot use named time zones, only fixed offsets and UTC.
- Step Functions JSONata and distributed Map, Google Workflows callbacks, ARM deployments above
  a resource group, SAM templates and CDK custom resources that run Node are not supported.
- Asynchronous Lambda and OCI function calls that are in flight when MCLE stops, and `--sidecars`
  containers, do not resume after a restart.

## [0.1.0] - 2026-12-07

### Added

- **Load balancers and function URLs:** ELBv2 listener rules and target registration, and
  Lambda function URLs. HTTP sent to a load balancer's DNS name is routed through its rules
  to fixed responses, redirects or Lambda targets; function URLs invoke their function with
  payload format 2.0.
- **DNS server:** an authoritative DNS server over UDP and TCP (port 5353, `--dns-port`) that
  answers for zones created through Route 53, Azure DNS and Private DNS, Cloud DNS, OCI DNS and
  IBM DNS Services, so applications can resolve the names they create.
- **Azure Monitor:** Log Analytics queries in KQL (execute, batch and metadata), the Logs
  Ingestion API, and Application Insights `track` for every telemetry type, so
  `azure-monitor-query`, `azure-monitor-ingestion` and the OpenTelemetry exporter work.
- **OCI Monitoring and Logging:** `PostMetricData`, `SummarizeMetricsData` with MQL,
  `ListMetrics`, alarm status and history with Notifications delivery, Logging ingestion
  `PutLogs` and Logging search.
- **IBM Cloud Logs and Monitoring:** the REST ingress and Lucene and DataPrime queries, and the
  Prometheus remote write and query API with a PromQL subset.
- **GCP Cloud Logging, Monitoring and Trace:** log entries with the Logging query language,
  log-based metrics, custom metric descriptors, time series with aligners and reducers, and
  Cloud Trace v2 span ingestion with the v1 read API, on the telemetry engine.
- **Telemetry engine:** log streams and events, metric series with per-period statistics and
  percentiles, alarm evaluation and trace spans, shared by every cloud. `--otlp-endpoint`
  exports what it ingests to an OpenTelemetry collector.
- **CloudWatch Logs:** log streams, putting, getting and filtering events with filter patterns,
  retention, `TestMetricFilter`, and metric filters that feed CloudWatch metrics.
- **CloudWatch metrics and alarms:** `PutMetricData`, `GetMetricStatistics`, `GetMetricData`
  with metric math, `ListMetrics`, alarm evaluation with history, `SetAlarmState` and SNS
  alarm actions, over the CBOR, JSON and query protocols.
- **AWS RDS:** DB instances, read replicas, Aurora clusters, subnet and parameter groups,
  snapshots and tags, with working endpoints on the dbserver engine.
- **IBM Cloud Databases:** the v5 API (deployments, users, connections, scaling, autoscaling,
  allowlists, configuration, backups, tasks). PostgreSQL, MySQL and Redis instances get working
  endpoints, and their resource keys carry connection credentials.
- **Database and cache endpoints:** ElastiCache, Azure Cache for Redis, Azure PostgreSQL,
  Azure SQL servers, Memorystore for Redis, Cloud SQL and OCI MySQL HeatWave return working
  endpoints, backed by external servers (`MCLE_EXTERNAL_*_URL`) or by containers started with
  `--sidecars docker`. Adds Azure SQL server and Memorystore for Redis control planes.
- **OCI NoSQL Database:** tables from DDL, indexes, rows with versions and TTL, and SQL
  queries and DML, on the kvdoc engine.
- **IBM Cloudant:** databases, documents with revisions, bulk operations, changes, and Mango
  queries with JSON indexes, on the kvdoc engine. IBM services accept gzip request bodies.
- **GCP Firestore and Datastore:** documents, entities, commits, transforms, structured
  queries and aggregations, on the kvdoc engine.
- **Azure Cosmos DB for NoSQL:** databases, containers, items, patch, SQL queries and
  transactional batches, on the kvdoc engine, sharing databases and containers with the ARM
  control plane.
- **Azure Table storage:** tables, entities, OData queries and entity group transactions, on
  the kvdoc engine. Also served for Cosmos DB's Table API endpoint.
- **DynamoDB:** items, queries, scans, secondary indexes, batches, transactions, time to live
  and DynamoDB Streams, on a new key-value document engine.
- **Terraform:** `mcle tf` runs Terraform or OpenTofu against the emulator with unmodified
  provider blocks. Emulator state is kept between runs in `.mcle/state.json`.
- **Terraform coverage:** the 50 most-used resource types pass `apply`, `plan` and `destroy` for
  all five major providers, on the current and the previous major version: `hashicorp/aws`,
  `hashicorp/azurerm`, `hashicorp/google`, `oracle/oci` and `IBM-Cloud/ibm`.
- **Identity:**
  - AWS STS and IMDSv2.
  - Entra ID token endpoints and Azure managed identity.
  - Google OAuth2, metadata server, STS and IAM Credentials.
  - OCI instance and resource principals.
  - IBM IAM tokens, trusted profiles and VPC instance identity.
  - CI OIDC tokens are accepted at every federation endpoint, optionally verified against
    `MCLE_OIDC_JWKS`.
- **IAM:** each cloud's policy language is evaluated in `audit` or `enforce` mode: AWS IAM,
  Azure RBAC, Google Cloud IAM, OCI policies and IBM IAM. Decisions are available at
  `/_mcle/iam/explain` and through `mcle iam explain`.
- **IAM enforce:** denied requests fail with each cloud's native error (`AccessDenied`,
  `AuthorizationFailed`, `PERMISSION_DENIED`, `NotAuthorizedOrNotFound`, `forbidden`). AWS also
  evaluates the resource policies of S3 buckets, SQS queues, SNS topics, KMS keys and Secrets
  Manager secrets, including cross-account access, `NotPrincipal` and the
  `aws:ResourceTag/*`, `aws:PrincipalTag/*` and `aws:ResourceAccount` condition keys.
  `mcle iam mode` switches the mode of a running instance.
- **IAM guardrails and conditions:**
  - AWS: Organizations (L2) with service control policies, permissions boundaries, and session
    policies and tags.
  - Azure: deny assignments, and ABAC conditions on role and deny assignments, including blob
    container and path conditions.
  - Google Cloud: IAM conditions on version 3 policies, and IAM v2 deny policies (L2).
  - OCI: dynamic-group matching rules, and policy `where` clauses with tag conditions.
  - IBM Cloud: context-based restrictions zones and rules (L2), enforced on the caller's IP.
- **Object notifications and lifecycle** (L2):
  - S3: notifications to SQS, SNS and EventBridge, and lifecycle expiration. IBM COS uses the
    same lifecycle.
  - Cloud Storage: Pub/Sub notifications and lifecycle `Delete` rules.
  - Azure Blob: `BlobCreated` and `BlobDeleted` on Event Grid system topics, and lifecycle
    management policies.
  - OCI Object Storage: object events through Events rules to Notifications topics, and
    lifecycle policies.
  - Rules run against the emulator clock, so `MCLE_CLOCK` and `/_mcle/clock/advance` can
    age objects in tests.
- **HTTPS:** the main port serves HTTPS as well as HTTP, with certificates for any hostname
  from a persistent local CA. `mcle ca export` writes the CA certificate.
- **Secrets:** one shared secrets engine provides versions, labels and stages, version states,
  scheduled destruction and soft deletion. It backs, all at L2:
  - AWS Secrets Manager.
  - Azure Key Vault secrets.
  - Google Cloud Secret Manager.
  - OCI Vault.
  - IBM Secrets Manager.
- **Keys:** one shared KMS engine does real cryptography: AES-256-GCM, RSA-OAEP and PKCS #1
  v1.5, RSA and ECDSA signatures, HMAC, key versions, scheduled destruction and imported
  material. It backs, all at L2:
  - AWS KMS: encryption contexts, data keys and key pairs, signing, MACs, rotation, aliases as
    key ids, and imported key material.
  - Azure Key Vault keys: encrypt, decrypt, wrap, unwrap, sign, verify, rotate, import and
    random bytes.
  - Google Cloud KMS: CRC32C checks, asymmetric and MAC keys, primary versions, scheduled
    destruction and import jobs.
  - OCI Vault keys: the crypto endpoint, key version deletion and key import.
  - IBM Key Protect: wrap, unwrap and rewrap with AAD, rotation and imported root keys.
- **Configuration:** one shared config engine provides revisions, ETag preconditions, labels,
  locks, history limits and snapshots. It backs:
  - AWS Systems Manager parameters (L2): versions, labels, paths and filters, `SecureString`
    through the KMS engine, and Secrets Manager references.
  - AWS AppConfig and AppConfig Data (L2): hosted versions, deployments from hosted, SSM and
    Secrets Manager sources, feature flags and configuration sessions.
  - Azure App Configuration (L2): stores, access keys and the `azconfig.io` data plane, with
    labels, locks, revisions, time travel and snapshots.
  - Google Cloud Parameter Manager (L2): parameters, named versions and rendering of Secret
    Manager references.
  - IBM App Configuration: the admin API (L1) and the configuration the client SDKs evaluate
    (L2).
- **Functions:** one shared function host runs Python and Node.js code, and `provided`
  runtimes, as local processes with warm workers, timeouts and log capture. No container
  engine is needed. It backs:
  - AWS Lambda (L2): zip and S3 code, versions and aliases, synchronous, event and dry-run
    invocations, concurrency, and triggers from SQS event source mappings, SNS, S3
    notifications and EventBridge.
  - Google Cloud Functions (L2): source uploads, deployment, HTTP calls on the function URL,
    and Pub/Sub event triggers.
  - Azure Functions (L2): Kudu zip deploy, HTTP triggers on `azurewebsites.net`, and function
    listing and keys through ARM.
  - IBM Code Engine functions (L2): inline and zipped code, and calls on the function
    endpoint.
  - OCI Functions: `InvokeFunction` (L1), which returns the request body.
- **Streams:** one shared log engine provides partitioned logs with offsets, retention,
  timestamps and consumer group offsets. It backs:
  - AWS Kinesis Data Streams (L2): shards routed by hash key, every shard iterator type,
    resharding, retention, encryption and monitoring settings, tags, resource policies and
    stream consumers.
  - OCI Streaming messages (L2): `PutMessages`, partition and group cursors, `GetMessages`,
    commits and group resets.
  - A Kafka protocol server (port 9092, or a free port under `mcle run`) with topics, produce
    and fetch, offsets by time, consumer groups with rebalancing, SASL PLAIN and OAUTHBEARER,
    and TLS on the same port.
  - An AMQP 1.0 server for the Event Hubs SDKs (port 5672, or a free port under `mcle run`):
    send, partition keys, batches, receive from an offset, sequence number or time, and hub
    and partition properties. Event hubs share their logs with Kafka topics.
  - Service Bus over the same AMQP port, on the queue engine: queues, topics and
    subscriptions, peek-lock and receive-and-delete, complete, abandon, dead-letter, lock
    renewal, peek and scheduled messages.
- **Container registry:** an OCI distribution server (port 5000, or a free port under
  `mcle run`) for `docker`, `crane`, `oras` and other registry clients. It supports chunked and
  monolithic uploads, cross-repository mounts, manifests by tag or digest, image indexes, tag
  and catalog listings, deletes, and the referrers API, with the Docker token flow. ECR runs on
  it at L2: `GetAuthorizationToken`, image listing, `BatchGetImage`, `PutImage`,
  `BatchDeleteImage` and the layer upload API. The other clouds' registry APIs read the same
  repositories at L2:
  - Azure: ACR's `/acr/v1` repository, tag and manifest API.
  - GCP: Artifact Registry Docker images, packages, versions and tags.
  - OCI: container images, with image counts on repositories.
  - IBM: image listing, digests, tagging, inspection and deletion.
- **Objects:** one shared object engine provides versions and delete markers, conditional
  requests, byte ranges, prefix and delimiter listings, and multipart uploads. S3 objects run on
  it at L2, including `ListObjectVersions`, `DeleteObjects` and the multipart operations.
  IBM COS, OCI Object Storage, Google Cloud Storage and Azure Blob storage run on it at L2 too:
  - IBM COS: the same S3 operations.
  - OCI: renames, object versions and multipart uploads.
  - Cloud Storage: generations and their preconditions, resumable uploads, compose and
    rewrite.
  - Azure Blob storage: staged blocks and block lists, versions, listings and copies.
- **OCI Secret Retrieval API:** `GetSecretBundle`, `GetSecretBundleByName` and
  `ListSecretBundleVersions`.
- **AWS:** the `awsQuery`, `ec2Query`, `restJson1`, `restXml` and `rpcv2Cbor` protocols. A
  service answers in every protocol its model declares.
- **AWS services:**
  - CloudFront, ACM, WAFv2, ElastiCache, EKS, Auto Scaling and Application Auto Scaling.
  - EC2 launch templates and VPC endpoints (gateway and interface).
  - CloudWatch Logs metric and subscription filters.
  - S3 bucket notification configuration.
- **Terraform `azapi` provider:** `azapi_resource`, `azapi_update_resource`,
  `azapi_resource_action` and the azapi data sources work with `mcle tf`.
- **Terraform state:** `backend "s3"` with `use_lockfile`, and `terraform_remote_state`, against
  the emulator's S3, with unmodified backend blocks
  ([Terraform](docs/terraform.md#state-backends)).
- **S3 addressing:** virtual-hosted bucket requests (`<bucket>.s3.<region>.amazonaws.com`, and
  `<bucket>.localhost` signed for S3) are routed like path-style ones, so IAM, fault injection
  and coverage see the right operation. `aws-chunked` uploads with trailing checksums are
  decoded. `mcle tf` no longer pins S3 to a path-style endpoint.
- **API versions:** older API versions are served alongside current ones, e.g. OCI Functions
  `20181201` and `20260325`.
- **Upstream tracking:** vendored API specifications are synced daily, and the official SDKs
  and Terraform providers are tested at their latest and minimum supported versions.
- **Documentation:**
  - User guides for installation, getting started, configuration, testing and CI, Terraform,
    identity and compatibility.
  - A security policy, code of conduct, and issue and pull request templates.

### Changed

- OCI timestamps always include milliseconds (`2030-01-01T00:00:00.000Z`), as OCI returns them.
- Google Cloud Secret Manager: `latest` resolves to the newest version whatever its state, as
  in Google Cloud. Accessing it while that version is disabled returns `FAILED_PRECONDITION`.
- S3 `DeleteBucket` returns `409 BucketNotEmpty` while the bucket holds objects, as S3 does.
- AWS Secrets Manager: `DeleteSecret` schedules deletion with a recovery window (30 days by
  default) instead of deleting at once, unless `ForceDeleteWithoutRecovery` is set.

- **Messaging:** a shared queue engine and a pub/sub engine.
  - The queue engine provides visibility timeouts, delays, retention, FIFO groups with
    deduplication, and dead-letter queues with redrive.
  - The pub/sub engine provides filter policies and HTTP push delivery with retries.
  - SQS message operations run on them at L2: sends, receives with long polling, deletes,
    visibility changes, batches, purges and message move tasks.
  - SNS `Publish` and `PublishBatch` run on them at L2. They deliver to SQS queues and to
    confirmed HTTP endpoints, with filter policies, raw delivery, per-protocol messages and
    FIFO topics.
  - EventBridge `PutEvents` matches events against enabled rules' patterns and delivers
    them to SQS targets, with `Input`, `InputPath` and input transformers.
    `TestEventPattern` is supported too.
  - GCP Pub/Sub over REST: publish, pull, acknowledge, ack deadlines, push subscriptions,
    attribute filters, ordering keys and dead-letter topics.
  - GCP Cloud Tasks dispatches HTTP tasks at their schedule time. Failed tasks are retried
    with the queue's backoff, and paused queues hold their tasks.
  - OCI Queue is a new service. Its admin and message APIs include visibility, batches,
    stats, purge and dead-letter queues.
  - OCI Notifications `PublishMessage` delivers to HTTPS subscriptions.
  - IBM Event Notifications gains sources, topics with rule filters, subscriptions, and
    `send_notifications` to webhook destinations.
  - Azure Queue storage is a new data-plane service on `<account>.queue.core.windows.net`.
    It covers queues, metadata, and messages with visibility, time-to-live, updates and peek.
  - Azure Event Grid is new. It covers topics and event subscriptions over ARM, and
    publishing in the Event Grid and CloudEvents schemas to webhooks and storage queues,
    with subject and advanced filters.

### Fixed

- OCI `ListContainerRepositories` returns a `ContainerRepositoryCollection`, not a bare array.
- Artifact Registry long-running operations carry `OperationMetadata`, so `.result()` works.
- SQS errors raise boto3's modelled exceptions, such as `QueueDoesNotExist`. Error responses
  now name the error shape and carry the query error code in `x-amzn-query-error`.
- IBM COS errors are written without an XML namespace. `ibm_boto3` read the previous errors as
  having an empty code.
- Deleting an IBM COS bucket that still holds objects or versions is refused with
  `409 BucketNotEmpty`, as the service does.
- S3 `PutBucketLifecycleConfiguration` and `GetBucketLifecycleConfiguration` return
  `x-amz-transition-default-minimum-object-size`. `hashicorp/aws` 5.x waited for it, so
  lifecycle configurations timed out on `apply`.
- Entra ID discovery documents name the authority the client called, such as
  `login.microsoftonline.com`. MSAL-based clients, including the `azapi` provider, rejected the
  previous issuer.
- Azure Blob storage answers Get and Set Blob Service Properties. `hashicorp/azurerm` 4.x waits
  on that call after creating a storage account, so `apply` previously hung for storage
  accounts, containers, blobs and function apps.
- A release tag that doesn't match the workspace version now fails the release in seconds,
  before any build.

## Earlier releases

Release candidates `0.1.0-rc.1` to `0.1.0-rc.8` are described on
[GitHub Releases](https://github.com/sangmeshcp/MCLE/releases).

[Unreleased]: https://github.com/sangmeshcp/MCLE/compare/v0.3.0...main
[0.3.0]: https://github.com/sangmeshcp/MCLE/releases/tag/v0.3.0
[0.2.0]: https://github.com/sangmeshcp/MCLE/releases/tag/v0.2.0
[0.1.0]: https://github.com/sangmeshcp/MCLE/releases/tag/v0.1.0
