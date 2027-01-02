# verifies(L1): aws/batch: RegisterJobDefinition, DescribeJobDefinitions, DeregisterJobDefinition
resource "aws_batch_job_definition" "test" {
  name = "tf-job"
  type = "container"

  container_properties = jsonencode({
    image   = "busybox"
    command = ["echo", "hello"]
    resourceRequirements = [
      { type = "VCPU", value = "1" },
      { type = "MEMORY", value = "128" },
    ]
  })

  retry_strategy {
    attempts = 2
  }

  timeout {
    attempt_duration_seconds = 120
  }
}
