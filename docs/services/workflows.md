# Workflows

Step Functions state machines and Google Workflows run inside MCLE. Each task is an ordinary
call to the emulator, made as the execution role or service account, so IAM modes, faults,
`--strict` and the coverage report apply to it. The design is
[RFC 0012](../../rfcs/0012-workflow-engine.md); where MCLE differs from the clouds is in
[decision 0052](../decisions/0052-workflows.md).

Waits and timeouts run on the MCLE clock. With `--clock fixed:...`,
`POST /_mcle/clock/advance` moves them forward.

## AWS Step Functions

Standard and Express state machines with JSONPath definitions.

- **Task resources:** Lambda functions, activities, and the `arn:aws:states:::` integrations
  for Lambda `invoke`, SQS `sendMessage`, SNS `publish`, EventBridge `putEvents`, DynamoDB
  `getItem`, `putItem`, `updateItem` and `deleteItem`, and nested `startExecution`. A limited
  list of `aws-sdk:` actions works too. Any other resource is refused.
- `.waitForTaskToken` works where AWS offers it on these integrations, and `.sync` for nested
  executions.
- For `StartSyncExecution`, turn off the SDK's host prefix (`inject_host_prefix=False` in
  boto3).
- `GetActivityTask` waits 5 seconds for a task, not 60.
- JSONata, distributed Map, aliases, redrive and `TestState` are not implemented.

## AWS Simple Workflow (SWF)

Domains, workflow and activity types, and executions with real histories. Deciders take decision
tasks, workers take activity tasks, and every decision except Lambda tasks is carried out: timers,
signals, cancellation, child workflows and continue-as-new.

Timers and timeouts follow the emulator's clock, so a test that starts MCLE with
`MCLE_CLOCK=fixed:<time>` can move an execution hours ahead with `POST /_mcle/clock/advance`.
A poll with no task answers after 5 seconds.

## Google Workflows

Workflows in YAML or JSON, run through the Workflow Executions API.

- The `googleapis` connectors are a limited list; any other connector, host or function is
  refused at deployment.
- Callbacks (`events.create_callback_endpoint`), revision history and step history are not
  implemented.

See [known gaps](../known-gaps.md) and [STATUS.md](../../STATUS.md) for each operation.

## OCI Data Flow

Applications and runs are records. **No Spark application is run:** a new run is `ACCEPTED` and
stays so until it is canceled, so a caller that waits for it to finish times out (in Terraform,
keep `oci_dataflow_invoke_run` asynchronous). Pools, private and SQL endpoints, run logs and
statements are not implemented.

## Azure Logic Apps

`Microsoft.Logic/workflows` stores a definition and whether the workflow is enabled. Nothing
runs: triggers do not fire, there are no runs and no callback URLs.

## Azure Data Factory and Synapse

Data Factory factories, pipelines, linked services, datasets, data flows, integration runtimes
and triggers, and Synapse workspaces, SQL pools, Spark pools and firewall rules, are records.
No pipeline, query or job runs. Starting or pausing a trigger or pool changes only its state.

## Google Dataflow

Jobs, and launches from classic and flex templates, are records. No pipeline runs: a job reports
`JOB_STATE_RUNNING` until it is cancelled or drained, its metrics and messages are empty, and a
template path is recorded without being read.
