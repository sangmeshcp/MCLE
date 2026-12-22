# verifies(L1): aws/apigatewayv2: CreateApi, DeleteApi, GetApi

resource "aws_apigatewayv2_api" "this" {
  name          = "mcle-tf-api"
  protocol_type = "HTTP"
  description   = "test"

  cors_configuration {
    allow_origins = ["https://example.com"]
    allow_methods = ["GET"]
    max_age       = 60
  }

  tags = { env = "test" }
}

output "endpoint" {
  value = aws_apigatewayv2_api.this.api_endpoint
}
