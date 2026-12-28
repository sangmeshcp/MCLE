# 0087: IBM, wave 8, part 2

Date: 2026-12-28. Status: accepted.

Continues [decision 0081](0081-ibm-oci-wave-8.md) for IBM Cloud: the operations official SDK
users and the Terraform provider call most that MCLE still lacked.

## Owner approvals (2026-12-28)

- IBM's official clients for Cloud Logs, Activity Tracker Event Routing and Logs Routing, for
  tests only ([decision 0062](0062-ibm-test-clients.md)). They are never a dependency of MCLE.
  IBM publishes no Cloud Monitoring client, so `ibm/monitoring` stays at L1.
- `ibm_code_engine_function` replaces `ibm_function_namespace` in
  `coverage/terraform/top50.toml`, because IBM withdrew the Cloud Functions service.

## Decisions

Most of what was added is stored configuration. Where MCLE cannot do what a setting asks, it
either refuses the request or says so below.

- **Code Engine**: a build run is created with status `failed` and a message saying that MCLE
  builds no container images. Bindings add the bound secret's values to the workload's
  environment as `PREFIX_KEY`. A `service_access` secret holds its resource key's credentials
  and does not return them.
- **Secrets Manager**: locks block deletion, and a locked previous version blocks rotation
  (412). Automatic rotation of `username_password` secrets happens on the next access after it
  falls due. Configurations are stored for IAM credentials and public certificates only.
- **Cloudant**: attachments, design and local documents, security objects, partitions,
  multi-query and revs diff. A partitioned database now requires `partition:id` document ids.
  Security objects are stored; access is decided by IAM.
- **VPC**: instance group members are real instances made from the template; deleting a group
  deletes them. VPN connections are always `down`.
- **IAM**: a custom role grants exactly its actions. Account settings are stored, not enforced.
- **DNS Services**: custom resolvers, forwarding rules, pools, monitors and load balancers.
  The resolver keeps no cache, so clearing it succeeds at once.
- **Key Protect**: aliases, `rotation` key policies, and `rotation` and `metrics` instance
  policies. Enabling dual authorization delete and other instance policy types answers 501.
- **Cloud Logs**: each instance endpoint keeps its own records.

## Limits

- Nothing flows through VPN gateways, load balancer policies, endpoint gateways, public address
  ranges, forwarding rules or DNS load balancers, and nothing is health checked: resolvers,
  pools and origins report healthy.
- Instance group scaling policies on metrics and scheduled actions never fire. Key Protect
  rotation schedules are recorded and never run.
- Container Registry retention policies delete nothing and quotas limit nothing.
- SMTP configurations stay `PENDING`: no domain is verified and no mail is sent.
- Atracker and Logs Routing keep configuration and route no events or logs.
- Uploaded custom image files are not read.

## Not done

- Cloudant views and search indexes (they need a JavaScript engine) and replication.
- Code Engine app instances and revisions, egress IPs and project status details.
- Secrets Manager tasks, secret, version and configuration actions, private certificate
  authorities, `delete_secret_version_data`.
- Event Notifications domains, tag subscriptions, metrics, pre-defined templates, SMTP
  allowed IPs and verification.
- DNS Services secondary zones, linked zones, access requests, record import and export.
- IAM policy, account settings, profile and action control templates and their assignments;
  service ID groups; identity providers and login settings.
- Key Protect import tokens (they need RSA unwrapping) and key version listing.
- Container Registry image trust, deleted image restore and `private_only` access.
- Resource Controller aliases, bindings and reclamations.
- Cloud Internet Services beyond [decision 0077](0077-ibm-terraform-types.md).
- VPC image export jobs, routing tables, file shares, VPN servers, bare metal and the other
  areas outside this wave's list.

## [VERIFY]

- IAM action names of the new operations, taken from IBM's permission naming and not from a
  published catalog.
- Secrets Manager: rotation refused while the previous version is locked; a month counted as 30
  days; the error codes of locked secrets.
- Code Engine omits `data` for `service_access` secrets (the Terraform provider expects no
  drift); the variable naming of bindings.
- DNS Services: the default forwarding rule's servers, resolver `health`, and the defaults of
  `profile` and `allow_disruptive_updates`.
- Container Registry: default quota limits and plan names.
- VPC: values MCLE invents for dedicated host profiles, public address ranges and VPN members.
