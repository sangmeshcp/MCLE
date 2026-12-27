# 0074: The AWS gaps left open after the fidelity runs

## Context

0068, 0069 and 0071 left AWS gaps: parts of IAM, DynamoDB global tables, S3 bucket ABAC and
metadata, and event lists that only grew. T0 services still had common operations at L0.

## Decision

- **IAM.** SAML providers, server and signing certificates, SSH public keys and virtual MFA devices
  are L2. MFA codes are real TOTP (RFC 6238) over the `ring` library already used. The seed is
  returned once. Private keys given with a server certificate are not returned.
- **MFA condition keys** follow AWS's guide "Configuring MFA-protected API access". Only
  `GetSessionToken` with a code makes credentials that carry MFA. A code sent with `AssumeRole`
  counts while the role's trust policy is judged, and the role's credentials carry none, also
  through chaining. Access keys have neither `aws:MultiFactorAuthPresent` nor
  `aws:MultiFactorAuthAge`, and MCLE knows that, so `Bool`, `BoolIfExists`, `Null` and `Numeric*`
  behave as on AWS.
- **Role trust policies are now judged.** Before this, `--iam enforce` judged `sts:AssumeRole` by
  the caller's identity policies alone. Now the trust policy has to allow it, with its conditions,
  including `sts:ExternalId` and `sts:RoleSessionName`. This can refuse calls that passed before.
  Root, unsigned requests and roles MCLE does not hold are not held to a trust policy.
- **The code reaches the evaluator, not the record.** STS declares the serial and code as
  `mcle:secret:` context, and `mcle-iam` drops that context before a decision is kept. The
  parity redactor treats `TokenCode` and authentication codes as secrets. No SDK trait changed.
- **`GetSessionToken`** with an access key needs no permission and no policy refuses it, as AWS
  documents.
- **DynamoDB global tables (2019.11.21).** The `kvdoc` engine links containers, so a write to one
  replica is applied to the others before the call returns. Strong consistency across regions is
  refused. `ReplicaUpdates` together with another table change is refused, and a refused call
  changes nothing.
- **S3.** When a bucket's ABAC setting is enabled, its tags are judged as `aws:ResourceTag` and
  `s3:BucketTag`, and are changed only through S3 Control. Metadata configurations are stored and
  read back (L1). No metadata tables are filled. Directory buckets are not done.
- **RDS and DAX events** are kept 14 days by the emulator's clock.
- **L0 operations** were picked by what an ordinary Terraform module or application needs before it
  can run at all, and done as whole lifecycles: EventBridge custom event buses (with their rules,
  permissions and tags), EC2 EBS volumes with attachment, and imported EC2 key pairs. These are the
  Terraform types `aws_cloudwatch_event_bus`, `aws_cloudwatch_event_bus_policy`,
  `aws_ebs_volume`, `aws_volume_attachment` and `aws_key_pair`. That choice rests on judgement of
  common use; no usage data was measured.
- A rule on a custom bus is stored as `<bus>/<rule>`. Rule names cannot hold `/`.

## Left out

- `CreateKeyPair`: it returns a new private key, and RSA key generation is not wired into EC2.
  `RunInstances` still does not check `KeyName`, so clients that pass an unknown name keep working.
- Snapshots, and volumes from `BlockDeviceMapping` at launch.
- Event bus resource policies are stored, not judged. No delivery from one bus to another, and no
  partner sources, archives or replays.
- Secrets Manager rotation and replication, Route 53 health checks, ECR registry settings and
  most CloudWatch Logs L0 operations.
- `DescribeTableReplicaAutoScaling`, the 2017 global tables, and the
  `dynamodb:CreateTableReplica` permission check.
- The rule that `GetSessionToken` credentials without MFA cannot call IAM or STS.
- `AssumeRoleWithSAML`, a QR code for MFA devices, and checking that a certificate matches its key.
- The provider's own acceptance tests were not run.

## [VERIFY]

Written from documentation or judgement, not observed on AWS:

- IAM: trimming of server certificate bodies; the SSH key fingerprint; whether a used MFA code can
  be used again; the quota numbers.
- STS: `aws:MultiFactorAuthPresent` is `false`, not absent, in temporary credentials without MFA
  (the guide says only that long-term credentials lack it); a session's MFA counts towards a
  trust policy when it assumes a role; the age is `0` for a code sent with `AssumeRole`.
- DynamoDB: expiry deletes on replicas carry no `userIdentity`; adding a replica turns streams on;
  deleting a replica table removes only that replica; replica errors are `ValidationException`.
- S3: both tag keys apply to bucket and object requests; `InvalidRequest` from `PutBucketTagging`
  with ABAC on; metadata error codes, action names, table bucket names and `ACTIVE` status.
- EventBridge: the error for deleting a bus that has rules.
- EC2: fingerprints of imported keys; the error for detaching a root volume; termination keeping
  volumes without `DeleteOnTermination`.
