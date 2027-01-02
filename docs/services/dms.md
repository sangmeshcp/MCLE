# Database Migration Service

Replication subnet groups, replication instances, endpoints, replication tasks, serverless
replication configurations and tags, for code and Terraform that manage DMS. They are records:
**no data is moved**.

- Subnet groups check that their EC2 subnets exist, share a VPC and span two zones.
- Tasks and configurations check their endpoints, instance and JSON documents, and a resource
  in use cannot be deleted.
- Endpoint passwords are kept hashed and never returned; passwords inside engine settings are
  dropped.

## Differences from AWS

`TestConnection` and starting or stopping a task or replication are not implemented. Table
statistics and connections are always empty, and a replication's status stays `created`.
