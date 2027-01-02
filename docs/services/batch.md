# Batch

The `batch` service keeps compute environments, job queues, job definitions and scheduling
policies, and runs submitted jobs as containers on the same runtime ECS tasks use.

Jobs run only when MCLE is started with `--sidecars docker` (or `podman`). Without it,
`SubmitJob` is refused and says so.

## What a job does

- Compute environments describe capacity: at most `maxvCpus` of jobs run at once in a managed,
  enabled environment, and Fargate jobs go only to Fargate environments.
- Queues are served by priority. A queue with a scheduling policy shares capacity by
  `weightFactor` and `computeReservation`.
- Dependencies, array jobs (up to 1000 children, including `SEQUENTIAL` and `N_TO_N`), retry
  strategies with `evaluateOnExit`, attempt timeouts, `CancelJob` and `TerminateJob` work.
- The container gets the `AWS_BATCH_*` variables, the credentials of `jobRoleArn`, and an
  `AWS_ENDPOINT_URL` for MCLE.
- Output goes to CloudWatch Logs, in `/aws/batch/job` unless the definition's `awslogs` options
  say otherwise. It is written as the execution role, else the job role, else the submitter.

## Not supported

Multi-node, EKS and ECS-properties jobs, unmanaged capacity (jobs stay `RUNNABLE`), secrets,
volumes, privileged containers, GPUs, service jobs and consumable resources.
