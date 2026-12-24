# 0053: Declared permissions

## Context

RFC 0018 (option A) lets an operation declare several permissions, judged one by one
([Permissions per operation](../permissions.md)). This records the choices the RFC left open, and
what is still not checked.

## Choices

- A request naming more than 200 different resources is refused. The count is of resources, not
  of checks: a `TransactWriteItems` asks for four actions on each of its tables, and DynamoDB
  allows 100 tables.
- `iam_action` and `resource` stay, and name the operation in logs, coverage and faults.
- A write transaction asks for `PutItem`, `UpdateItem` and `DeleteItem`, and no `Deny` on
  `ConditionCheckItem`, on every table any of its items names. AWS asks only for each item's own
  action; MCLE has asked for all of them since 0.2.0.
- **Instance profiles.** `iam:PassRole` names a role and the request names a profile. The AWS
  evaluator looks the profile up and checks each role in it. A profile it does not hold, or one
  with no role, is judged as any role (`role/*`).
- **Launch templates** are checked when they are created, on the profile in the template.
  `RunInstances` does not read templates, so a user who may create a template needs
  `iam:PassRole` there, which AWS asks for only at launch.
- **Copies.** The source is the `x-amz-copy-source` header, whichever of `PutObject`,
  `CopyObject`, `UploadPart` and `UploadPartCopy` the request was routed to. A source with a
  `versionId` needs `s3:GetObject`, not `s3:GetObjectVersion`.
- A plain member sent both in the query and in the body is judged on both.
- A DynamoDB item operation refuses a table ARN with anything behind the table's name, which IAM
  would judge as something else.
- An explicit deny in a permissions boundary or session policy now applies where no identity
  policy allows the action (it matters for `deny-only` checks).

## Not checked

- An instance profile's role changes after the launch: `iam:AddRoleToInstanceProfile` does not
  ask for `iam:PassRole`. [VERIFY] what AWS asks there.
- `RunInstances` with a launch template: see above. Templates made before enforcement was turned
  on are never checked. Spot and Fleet requests are not checked.
- Roles named by an attribute name and value pair (`SetTopicAttributes`,
  `SetSubscriptionAttributes`), and by API Gateway `patchOperations` or an imported definition.
- ECS `CreateService` and `UpdateService` `role`, and EC2 flow log delivery roles.
- Lambda, and other services that run as a role, find it by the name at the end of its ARN. A
  role path in a request is judged as written.

## Unconfirmed

[VERIFY] The `iam:PassedToService` values for `rds` (`rds.amazonaws.com` for domain and
associated roles, `ec2.amazonaws.com` for the custom instance profile), EKS Auto Mode node roles
(`eks.amazonaws.com`), S3 replication (`s3.amazonaws.com`), SES event destinations
(`ses.amazonaws.com`), SNS delivery roles (`sns.amazonaws.com`) and WAF guardrail roles
(`wafv2.amazonaws.com`) were not confirmed against a live account.
