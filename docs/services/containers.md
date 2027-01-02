# Containers

`mcle start --sidecars docker` (or `podman`, or `MCLE_SIDECARS`) lets these services run your
containers. It is off by default. Running containers needs MCLE 0.3.0 or
later.

> **Rootful Docker or Podman on Linux.** The Docker CI job runs containers of every service below.
> Podman has not been tried, and Docker Desktop and rootless engines are not expected to work.

| Service | What runs | HTTP requests |
|---|---|---|
| Amazon ECS | `RunTask` tasks; services keep their desired count | Through an ALB target group the service names |
| Cloud Run | Services, and job executions | The service's `uri` (`https://<service>-<hash>.<region>.run.app`) |
| Azure Container Apps | Apps, with stop and start | The app's `fqdn`, when ingress is external |
| Azure Container Instances | Container groups, with stop, start, restart and logs | `<dnsNameLabel>.<location>.azurecontainer.io`, for a public address |
| IBM Code Engine | Apps, and job runs | The app's `endpoint` |
| OCI Container Instances | Instances, with stop, start, restart and logs | None |

Send requests for those hostnames to MCLE with the `Host` header, as for function URLs:

```sh
curl -H 'Host: web-0123456789.us-central1.run.app' http://localhost:4700/
```

## Without `--sidecars`

Where a container would have to run, the call fails with `501` and names the flag: `RunTask`, an
ECS service with a desired count above 0, a Cloud Run or Code Engine job run, and creating a
container group or container instance. ECS services with a desired count of 0, Cloud Run
services, container apps and Code Engine apps stay records, as before.

## What a container may do

- Privileged mode, host paths and volumes, host networking, added capabilities, devices and
  similar settings are refused with the cloud's own error. Nothing is stored.
- No new privileges, and no `NET_RAW`. Unlike functions, the image's other default
  capabilities stay, because servers need them to bind low ports and change user.
- Memory, CPU and process limits follow the request.
- No mounts, no published ports: MCLE connects to the container's address.
- **No internet**, unless `MCLE_CONTAINER_EGRESS=1`. Containers reach MCLE only, and endpoint
  variables that name MCLE are rewritten.
- Environment values and secrets are handed over in a private file, never on a command line.
- Images are pulled as for [functions](functions.md#images-and-pulls). Names of ECR, Artifact
  Registry, Container Registry, ACR, ICR and OCIR are read from [MCLE's registry](registry.md)
  when it is served.
- Containers are removed on delete, reset and stop. An import or restart runs services and apps
  again. Jobs are not run again.

## ECS records

These work with or without `--sidecars`:

- Clusters: create, list, describe, delete, settings, capacity providers, tags.
- Capacity providers of Auto Scaling groups: create, describe, update, delete. `FARGATE` and
  `FARGATE_SPOT` exist. They are records: nothing places tasks by them or scales a group, and
  the group is not checked to exist. Managed Instances providers are refused.
- Task definitions: register, describe, list, list families, deregister, delete (inactive
  revisions, which stay in `DELETE_IN_PROGRESS`), tags.
- Services: tags, besides the calls above.
- Container instances and attributes: register, describe, list, drain, deregister. No agent
  runs, and tasks consume none of an instance's resources. `StartTask` places a task on a
  registered instance and needs `--sidecars`, as `RunTask` does.
- Task sets of services with the `EXTERNAL` deployment controller. Daemons are not implemented.

## Credentials and permissions

- ECS tasks with a task role receive temporary credentials of that role, as
  `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN`, and at the URL in
  `AWS_CONTAINER_CREDENTIALS_FULL_URI`. SDKs refuse that URL because it is not a loopback
  address, so they use the variables.
- `awslogs` delivers to CloudWatch Logs as the execution role. `secrets` are read from Secrets
  Manager or Parameter Store as that role.
- Cloud Run, Azure, IBM and OCI workloads receive **no** identity credentials.
- Handing over an identity is checked under `--iam enforce`: `iam:PassRole` (ECS),
  `iam.serviceAccounts.actAs` (Cloud Run, with `--sidecars`), and
  `Microsoft.ManagedIdentity/userAssignedIdentities/assign/action` (Container Apps and
  Container Instances, with `--sidecars`). IBM and OCI have no such permission.

## Limits

- At most 100 running instances, 20 replicas of a service or app, 1,000 tasks of a job and 10
  containers in a task.
- Nothing scales to zero or on load: an app or service runs its minimum, at least one.
- A stop removes the container at once, with no grace period.
- ECS: no deployments, health checks, volumes or service discovery; target group health does
  not reflect the tasks. Cloud Run: no revisions, traffic splitting, Secret Manager
  variables or execution tasks API. Azure: no Container Apps jobs, revisions or log streaming.
  Code Engine: no secret or config map references and no job run logs. OCI: no hostnames.
- Logs of container groups and container instances are kept in memory: 2,000 lines a container.
- Kubernetes clusters (EKS, GKE, AKS, IKS, OKE) are separate: see [Kubernetes](kubernetes.md).

## AWS App Runner

Services, connections, auto scaling configurations, VPC connectors, tags, pause and resume,
deployments and `ListOperations` are served as a control plane. No container is built or run and
the service URL does not answer. A call that starts an operation answers
`OPERATION_IN_PROGRESS`, and the next read of the service finds it `RUNNING`, `PAUSED` or
`DELETED`; a call made before that read gets `InvalidStateException`. A connection needs no
console handshake. Custom domains, observability configurations and VPC ingress connections are
not implemented.

## Google Cloud Build triggers

Build triggers, global and regional, are stored records: exactly one event source and one build
description are required. MCLE watches no repository, topic or webhook and runs no build, so
`triggers.run`, `triggers.webhook` and the builds API are not implemented.

## Google Cloud Deploy

Delivery pipelines, targets and custom target types with IAM policies, as records; a pipeline's
condition says which of its targets exist. Nothing is rendered or deployed: releases, rollouts,
rollbacks, automations and deploy policies are not implemented.
