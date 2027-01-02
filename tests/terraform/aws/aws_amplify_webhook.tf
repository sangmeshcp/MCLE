# verifies(L1): aws/amplify: CreateWebhook, GetWebhook, DeleteWebhook
resource "aws_amplify_app" "test" {
  name = "tf-webhook"
}

resource "aws_amplify_branch" "test" {
  app_id      = aws_amplify_app.test.id
  branch_name = "main"
}

resource "aws_amplify_webhook" "test" {
  app_id      = aws_amplify_app.test.id
  branch_name = aws_amplify_branch.test.branch_name
  description = "ci"
}
