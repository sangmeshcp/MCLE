# verifies(L1): aws/iot: CreateRoleAlias, DescribeRoleAlias, DeleteRoleAlias
resource "aws_iam_role" "test" {
  name = "tf-iot-role-alias"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "credentials.iot.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}

resource "aws_iot_role_alias" "test" {
  alias               = "tf-camera"
  role_arn            = aws_iam_role.test.arn
  credential_duration = 900
}
