# verifies(L1): aws/ecs: CreateCapacityProvider, DescribeCapacityProviders, DeleteCapacityProvider

resource "aws_ecs_capacity_provider" "this" {
  name = "mcle-tf-provider"
  auto_scaling_group_provider {
    auto_scaling_group_arn = "arn:aws:autoscaling:us-east-1:000000000000:autoScalingGroup:uuid:autoScalingGroupName/mcle-tf"
    managed_scaling {
      status          = "ENABLED"
      target_capacity = 80
    }
  }
  tags = { env = "test" }
}
