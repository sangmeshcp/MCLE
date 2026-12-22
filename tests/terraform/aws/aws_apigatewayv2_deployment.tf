# verifies(L1): aws/apigatewayv2: CreateApi, CreateDeployment, CreateRoute, DeleteDeployment, GetDeployment

resource "aws_apigatewayv2_api" "this" {
  name          = "mcle-tf-deployment"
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

resource "aws_apigatewayv2_deployment" "this" {
  api_id      = aws_apigatewayv2_api.this.id
  description = "first"
  depends_on  = [aws_apigatewayv2_route.this]
}

resource "aws_apigatewayv2_stage" "this" {
  api_id        = aws_apigatewayv2_api.this.id
  name          = "prod"
  deployment_id = aws_apigatewayv2_deployment.this.id
}
