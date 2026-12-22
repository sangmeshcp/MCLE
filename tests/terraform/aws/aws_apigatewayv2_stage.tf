# verifies(L1): aws/apigatewayv2: CreateApi, CreateStage, DeleteStage, GetStage

resource "aws_apigatewayv2_api" "this" {
  name          = "mcle-tf-stage"
  protocol_type = "HTTP"
}

resource "aws_apigatewayv2_stage" "this" {
  api_id      = aws_apigatewayv2_api.this.id
  name        = "$default"
  auto_deploy = true

  stage_variables = { name = "value" }
  tags            = { env = "test" }
}
