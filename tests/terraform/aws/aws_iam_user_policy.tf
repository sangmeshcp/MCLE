# verifies(L1): aws/iam: PutUserPolicy, GetUserPolicy, DeleteUserPolicy

resource "aws_iam_user" "u" {
  name = "mcle-tf-inline-user"
}

resource "aws_iam_user_policy" "this" {
  name = "mcle-tf-inline"
  user = aws_iam_user.u.name
  policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = ["s3:ListBucket"], Resource = "*" }]
  })
}
