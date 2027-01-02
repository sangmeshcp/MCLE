# verifies(L1): aws/config: PutConfigRule, DescribeConfigRules, DeleteConfigRule

resource "aws_iam_role" "config" {
  name = "mcle-tf-config-rule"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "config.amazonaws.com" } }]
  })
}

resource "aws_config_configuration_recorder" "this" {
  name     = "mcle-tf"
  role_arn = aws_iam_role.config.arn
}

resource "aws_config_config_rule" "this" {
  name = "mcle-tf"

  source {
    owner             = "AWS"
    source_identifier = "S3_BUCKET_VERSIONING_ENABLED"
  }

  tags       = { env = "test" }
  depends_on = [aws_config_configuration_recorder.this]
}
