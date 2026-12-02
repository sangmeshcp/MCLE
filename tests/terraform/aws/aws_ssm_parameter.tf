# verifies(L1): aws/ssm: DeleteParameter, DescribeParameters, GetParameter, ListTagsForResource, PutParameter

resource "aws_ssm_parameter" "this" {
  name  = "/mcle/tf/param"
  type  = "SecureString"
  value = "s3cret"
  tags  = { env = "test" }
}
