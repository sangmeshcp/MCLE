# verifies(L2): aws/codedeploy: CreateDeploymentGroup, GetDeploymentGroup, DeleteDeploymentGroup, CreateDeploymentConfig, GetDeploymentConfig, DeleteDeploymentConfig

resource "aws_iam_role" "this" {
  name = "mcle-tf-deploy"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { Service = "codedeploy.amazonaws.com" }, Action = "sts:AssumeRole" }]
  })
}

resource "aws_codedeploy_app" "this" {
  name = "mcle-tf-grouped"
}

resource "aws_codedeploy_deployment_config" "this" {
  deployment_config_name = "mcle-tf-config"

  minimum_healthy_hosts {
    type  = "HOST_COUNT"
    value = 1
  }
}

resource "aws_codedeploy_deployment_group" "this" {
  app_name               = aws_codedeploy_app.this.name
  deployment_group_name  = "mcle-tf-group"
  service_role_arn       = aws_iam_role.this.arn
  deployment_config_name = aws_codedeploy_deployment_config.this.id

  ec2_tag_filter {
    key   = "env"
    type  = "KEY_AND_VALUE"
    value = "test"
  }

  auto_rollback_configuration {
    enabled = true
    events  = ["DEPLOYMENT_FAILURE"]
  }
}
