# verifies(L1): aws/iam: AttachRolePolicy, CreatePolicy, CreateRole, DeletePolicy, DeleteRole, DetachRolePolicy, GetPolicy, GetPolicyVersion, GetRole, ListAttachedRolePolicies, ListInstanceProfilesForRole, ListPolicyVersions, ListRolePolicies

resource "aws_iam_role" "r" {
  name = "mcle-tf-r"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "lambda.amazonaws.com" } }]
  })
}

resource "aws_iam_policy" "p" {
  name   = "mcle-tf-policy"
  policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Action = "s3:GetObject", Resource = "*" }] })
}

resource "aws_iam_role_policy_attachment" "this" {
  role       = aws_iam_role.r.name
  policy_arn = aws_iam_policy.p.arn
}
