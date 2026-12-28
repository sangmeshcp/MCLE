# 0084: AWS tier 1: what was added, and where it stops

The second tier of AWS services gets the operations that boto3 users and the Terraform AWS
provider call most: Step Functions, Cognito, ELBv2, Route 53, Auto Scaling, SES, CloudFront,
MSK, ACM, ECS, EKS, WAF and AppConfig. No engine trait, public API or dependency changed.

## Choices

- **Distributed Map** is one task of the existing workflow engine. Its runner reads the items,
  starts one execution per batch and waits. Redrive resumes a failed execution from the state
  that failed; a Map Run keeps the child results that succeeded.
- **Custom authentication** covers `CUSTOM_CHALLENGE` only. `SRP_A` as a first custom
  challenge is refused.
- **External identity providers** are records. MCLE does not federate to them.
- **Trust stores** read their CA bundle from S3 as the caller and keep its certificate count.
- **Lifecycle hooks never pause an instance.** Pausing would hold every group with a hook below
  capacity until something completed the action, which breaks existing fixtures that declare
  hooks. `CompleteLifecycleAction` therefore finds no active action. An instance refresh is
  complete when it starts.
- **SES receipt rules** are recorded; no mail is received. A topic for identity notifications
  is refused, because nothing would be published to it.
- **MSK configurations** are recorded and cannot be attached to a cluster, as before. A missing
  configuration answers `BadRequestException` "Configuration ARN does not exist", which the
  Terraform provider reads as deleted.
- **AppConfig extensions** run Lambda actions at four points, as the action's `RoleArn`, which
  the caller must be allowed to pass. Other URIs and points are refused.

## Not done

- Cognito user import (needs a job and an upload URL).
- ECS task sets (each would need a workload of its own), attributes (no container instances).
- Route 53 traffic policies and DNSSEC.
- ELBv2 trust store revocation lists and bundle downloads.
- Nothing new for Kinesis and ElastiCache: what remained at L0 is rarely called, and snapshots
  or `SubscribeToShard` need data-plane work.
- No Terraform fixture for `aws_launch_configuration`: the provider calls
  `ec2.DescribeImages`, which is L0.

## `[VERIFY]`

- Distributed Map: the set and order of history events; failed items left out of the output
  under a tolerated-failure threshold; the default label; `UpdateMapRun` on a finished run;
  redrive running a whole Parallel or inline Map state again.
- Cognito: the message when the classic flow is off; the device record shape; the custom
  challenge parameters after a wrong answer.
- ELBv2 SSL policy protocols; EKS cluster version list and support status; MSK version list;
  WAF managed rule group list.
- Whether AppConfig requires `RoleArn` for a Lambda action (MCLE does).
