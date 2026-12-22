# verifies(L1): aws/apigatewayv2: CreateApi, CreateIntegration, CreateRoute, DeleteRoute, GetRoute

resource "aws_apigatewayv2_api" "this" {
  name          = "mcle-tf-route"
  protocol_type = "HTTP"
}

resource "aws_apigatewayv2_integration" "this" {
  api_id             = aws_apigatewayv2_api.this.id
  integration_type   = "HTTP_PROXY"
  integration_method = "ANY"
  integration_uri    = "http://localhost:9999/"
}

resource "aws_apigatewayv2_route" "this" {
  api_id    = aws_apigatewayv2_api.this.id
  route_key = "GET /items/{id}"
  target    = "integrations/${aws_apigatewayv2_integration.this.id}"
}
