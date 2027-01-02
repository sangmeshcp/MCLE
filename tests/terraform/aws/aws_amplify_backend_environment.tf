# verifies(L1): aws/amplify: CreateBackendEnvironment, GetBackendEnvironment, DeleteBackendEnvironment
resource "aws_amplify_app" "test" {
  name = "tf-backend"
}

resource "aws_amplify_backend_environment" "test" {
  app_id           = aws_amplify_app.test.id
  environment_name = "dev"
}
