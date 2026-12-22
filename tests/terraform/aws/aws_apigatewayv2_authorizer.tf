# verifies(L1): aws/apigatewayv2: CreateApi, CreateAuthorizer, DeleteAuthorizer, GetAuthorizer

resource "aws_apigatewayv2_api" "this" {
  name          = "mcle-tf-authorizer"
  protocol_type = "HTTP"
}

resource "aws_apigatewayv2_authorizer" "this" {
  api_id           = aws_apigatewayv2_api.this.id
  name             = "jwt"
  authorizer_type  = "JWT"
  identity_sources = ["$request.header.Authorization"]

  jwt_configuration {
    issuer   = "http://localhost:9999/issuer"
    audience = ["app"]
  }
}
