# verifies(L1): aws/fis: CreateExperimentTemplate, GetExperimentTemplate, DeleteExperimentTemplate
resource "aws_iam_role" "test" {
  name = "tf-fis"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "fis.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}

resource "aws_fis_experiment_template" "test" {
  description = "stop tagged instances"
  role_arn    = aws_iam_role.test.arn

  stop_condition {
    source = "none"
  }

  action {
    name      = "stop"
    action_id = "aws:ec2:stop-instances"

    parameter {
      key   = "startInstancesAfterDuration"
      value = "PT5M"
    }

    target {
      key   = "Instances"
      value = "app"
    }
  }

  target {
    name           = "app"
    resource_type  = "aws:ec2:instance"
    selection_mode = "COUNT(1)"

    resource_tag {
      key   = "chaos"
      value = "true"
    }
  }

  tags = {
    Name = "tf-fis"
  }
}
