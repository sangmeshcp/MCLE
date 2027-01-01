# LocalStack parity plan

Goal: every AWS service and operation LocalStack documents as implemented works on MCLE at L2, and
so do its Azure services. Source: the service pages of docs.localstack.cloud, read 2027-01-01.
Exact operations: [localstack-gaps.md](localstack-gaps.md).

## Where we stand (AWS)

| | Count |
|---|---|
| LocalStack service pages | 104 |
| We have the service | 51 |
| We do not | 53 |
| Operations LocalStack implements | 3,649 |
| Ours at L2 | 1,596 (44 %) |
| Missing in services we have | 740 |
| Missing in services we do not have | 1,313 |

LocalStack's "Implemented" does not say how deep an operation goes, so the numbers compare breadth.

## Waves

1. **Everyday services we already have (A1-A3).** EC2 networking; Lambda, S3, API Gateway, DynamoDB,
   Kinesis, EventBridge archives, SNS, Secrets Manager; RDS with its Data API, Systems Manager, Logs
   Insights, ECS, ECR, CloudFormation StackSets, classic ELB, the older Elasticsearch API.
2. **New services with no container.** AppSync, Batch (on the container runtime), CloudTrail, Config,
   EFS, Backup, Cloud Map, Route 53 Resolver, RAM, Resource Groups, Cloud Control, Verified
   Permissions, Private CA, SWF, Code* services, IoT, Transfer, Shield, Support, Cost Explorer,
   Account, Glacier, S3 Tables, S3 Files, EventBridge v2, Lambda web functions.
3. **Services that need an engine in a container.** DocumentDB, Neptune, Amazon MQ, Glue jobs and EMR
   (Spark), Athena, Redshift and its Data API, MWAA (Airflow), Flink, Timestream, DSQL, SageMaker,
   Transcribe, Lambda microVMs, Bedrock AgentCore. Each image needs a licence check and the owner's yes.
4. **Azure.** Any ARM resource can be created and read today. Missing: Resource Graph queries, Durable
   Task, and behaviour for Front Door/CDN, Firewall, scale sets, metric alerts and autoscale.
5. **Tools.** Lambda hot reload and remote debugging, IAM policy generation from recorded calls,
   importing resources from a real account, MCP server, snapshot sharing through the user's own bucket.

Other clouds keep what they have; where a wave-2 or wave-3 engine has a Google, Oracle or IBM
counterpart, its facade is built in the same wave.

## Rules

AGENTS.md applies: new service = new crate, L2 needs an SDK test, no dependency outside DESIGN §20.
Model files come from aws/api-models-aws, already an approved source.
