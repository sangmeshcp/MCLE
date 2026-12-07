# verifies(L1): aws/iam: ListAttachedRolePolicies

resource "aws_iam_role" "r" {
  name = "mcle-tf-exclusive"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "lambda.amazonaws.com" } }]
  })
}

resource "aws_iam_policy" "p" {
  name   = "mcle-tf-exclusive-policy"
  policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Action = "logs:*", Resource = "*" }] })
}

resource "aws_iam_role_policy_attachment" "p" {
  role       = aws_iam_role.r.name
  policy_arn = aws_iam_policy.p.arn
}

resource "aws_iam_role_policy_attachments_exclusive" "this" {
  role_name   = aws_iam_role.r.name
  policy_arns = [aws_iam_policy.p.arn]
  depends_on  = [aws_iam_role_policy_attachment.p]
}
