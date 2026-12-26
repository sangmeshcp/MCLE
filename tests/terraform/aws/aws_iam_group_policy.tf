# verifies(L1): aws/iam: PutGroupPolicy, GetGroupPolicy, DeleteGroupPolicy

resource "aws_iam_group" "g" {
  name = "mcle-tf-group-inline"
}

resource "aws_iam_group_policy" "this" {
  name   = "read"
  group  = aws_iam_group.g.name
  policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Action = "s3:GetObject", Resource = "*" }] })
}
