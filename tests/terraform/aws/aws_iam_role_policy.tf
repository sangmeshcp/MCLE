# verifies(L1): aws/iam: CreateRole, DeleteRole, DeleteRolePolicy, GetRole, GetRolePolicy, ListAttachedRolePolicies, ListInstanceProfilesForRole, ListRolePolicies, PutRolePolicy

resource "aws_iam_role" "r" {
  name = "mcle-tf-r"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "lambda.amazonaws.com" } }]
  })
}

resource "aws_iam_role_policy" "this" {
  name   = "inline"
  role   = aws_iam_role.r.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Action = "sqs:*", Resource = "*" }] })
}
