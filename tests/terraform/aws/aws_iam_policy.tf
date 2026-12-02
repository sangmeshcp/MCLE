# verifies(L1): aws/iam: CreatePolicy, DeletePolicy, GetPolicy, GetPolicyVersion, ListPolicyVersions

resource "aws_iam_policy" "p" {
  name   = "mcle-tf-policy"
  policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Action = "s3:GetObject", Resource = "*" }] })
}
