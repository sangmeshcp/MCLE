# verifies(L1): aws/iam: AttachGroupPolicy, DetachGroupPolicy, ListAttachedGroupPolicies, ListPolicies

resource "aws_iam_group" "g" {
  name = "mcle-tf-group-attached"
}

data "aws_iam_policy" "read" {
  name = "AmazonS3ReadOnlyAccess"
}

resource "aws_iam_group_policy_attachment" "this" {
  group      = aws_iam_group.g.name
  policy_arn = data.aws_iam_policy.read.arn
}
