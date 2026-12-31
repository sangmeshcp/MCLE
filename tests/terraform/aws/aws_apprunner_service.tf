# verifies(L1): aws/apprunner: CreateService, DescribeService, DeleteService, ListTagsForResource, CreateAutoScalingConfiguration, DescribeAutoScalingConfiguration, DeleteAutoScalingConfiguration

resource "aws_apprunner_auto_scaling_configuration_version" "this" {
  auto_scaling_configuration_name = "mcle-tf-scaling"
  max_concurrency                 = 50
  max_size                        = 10
  min_size                        = 2
}

resource "aws_apprunner_service" "this" {
  service_name                   = "mcle-tf-service"
  auto_scaling_configuration_arn = aws_apprunner_auto_scaling_configuration_version.this.arn

  source_configuration {
    image_repository {
      image_identifier      = "public.ecr.aws/aws-containers/hello-app-runner:latest"
      image_repository_type = "ECR_PUBLIC"
      image_configuration {
        port = "8000"
      }
    }
    auto_deployments_enabled = false
  }

  tags = { env = "test" }
}
