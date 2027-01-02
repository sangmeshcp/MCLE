# verifies(L1): aws/batch: CreateJobQueue, DescribeJobQueues, UpdateJobQueue, DeleteJobQueue
resource "aws_batch_compute_environment" "test" {
  name = "tf-batch-queue"
  type = "MANAGED"

  compute_resources {
    type               = "FARGATE"
    max_vcpus          = 4
    subnets            = ["subnet-12345678"]
    security_group_ids = ["sg-12345678"]
  }
}

resource "aws_batch_job_queue" "test" {
  name     = "tf-queue"
  state    = "ENABLED"
  priority = 1

  compute_environment_order {
    order               = 1
    compute_environment = aws_batch_compute_environment.test.arn
  }
}
