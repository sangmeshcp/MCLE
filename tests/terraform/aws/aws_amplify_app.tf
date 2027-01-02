# verifies(L1): aws/amplify: CreateApp, GetApp, DeleteApp
resource "aws_amplify_app" "test" {
  name        = "tf-site"
  description = "records only"

  environment_variables = {
    ENV = "test"
  }

  custom_rule {
    source = "/<*>"
    status = "404"
    target = "/index.html"
  }

  tags = {
    team = "a"
  }
}
