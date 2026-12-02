# verifies(L1): aws/iam: CreateRole, DeleteRole, GetRole, ListAttachedRolePolicies, ListInstanceProfilesForRole, ListRolePolicies

resource "aws_iam_role" "this" {
  name = "mcle-tf-role"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "lambda.amazonaws.com" } }]
  })
  tags = { env = "test" }
}
