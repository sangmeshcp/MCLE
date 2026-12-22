# verifies(L1): aws/apigatewayv2: CreateApi, CreateIntegration, DeleteApi, DeleteIntegration, GetApi, GetIntegration

resource "aws_apigatewayv2_api" "this" {
  name          = "mcle-tf-integration"
  protocol_type = "HTTP"
}

resource "aws_apigatewayv2_integration" "this" {
  api_id             = aws_apigatewayv2_api.this.id
  integration_type   = "HTTP_PROXY"
  integration_method = "ANY"
  integration_uri    = "http://localhost:9999/"
}
