# Fault Injection Service

Experiments act on MCLE's own resources, as the template's `roleArn`, so IAM enforcement
applies to what an experiment may do (`cloudwatch:DescribeAlarms` too, for alarm stop conditions).

| Action | Effect |
|---|---|
| `aws:fis:wait` | waits for `duration` |
| `aws:ec2:stop-instances` | stops the instances, and starts them again after `startInstancesAfterDuration` |
| `aws:ec2:reboot-instances` | reboots the instances |
| `aws:ec2:terminate-instances` | terminates the instances |
| `aws:ecs:stop-task` | stops the tasks |

Targets are resource ARNs, or EC2 instances by tag, with `ALL`, `COUNT(n)` or `PERCENT(n)`.
`startAfter` orders actions. A CloudWatch alarm stop condition ends the experiment when the alarm
is in `ALARM`, and `StopExperiment` ends it early. Every other action, target filters, logs,
reports and multi-account experiments are refused.
