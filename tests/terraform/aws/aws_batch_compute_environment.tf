# verifies(L1): aws/batch: CreateComputeEnvironment, DescribeComputeEnvironments, UpdateComputeEnvironment, DeleteComputeEnvironment
resource "aws_batch_compute_environment" "test" {
  name = "tf-batch"
  type = "MANAGED"

  compute_resources {
    type               = "FARGATE"
    max_vcpus          = 4
    subnets            = ["subnet-12345678"]
    security_group_ids = ["sg-12345678"]
  }

  tags = { team = "a" }
}
