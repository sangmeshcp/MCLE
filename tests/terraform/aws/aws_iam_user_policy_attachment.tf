# verifies(L1): aws/iam: AttachUserPolicy, CreatePolicy, CreateUser, DeletePolicy, DeleteUser, DetachUserPolicy, GetPolicy, GetPolicyVersion, GetUser, ListAttachedUserPolicies, ListGroupsForUser, ListPolicyVersions

resource "aws_iam_user" "u" {
  name = "mcle-tf-attuser"
}

resource "aws_iam_policy" "p" {
  name   = "mcle-tf-policy"
  policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Action = "s3:GetObject", Resource = "*" }] })
}

resource "aws_iam_user_policy_attachment" "this" {
  user       = aws_iam_user.u.name
  policy_arn = aws_iam_policy.p.arn
}
