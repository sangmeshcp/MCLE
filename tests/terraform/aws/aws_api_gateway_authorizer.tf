# verifies(L1): aws/apigateway: CreateAuthorizer, GetAuthorizer, DeleteAuthorizer

resource "aws_api_gateway_rest_api" "this" {
  name = "mcle-tf-authorizer"
}

resource "aws_api_gateway_authorizer" "this" {
  rest_api_id    = aws_api_gateway_rest_api.this.id
  name           = "token"
  authorizer_uri = "arn:aws:apigateway:us-east-1:lambda:path/2015-03-31/functions/arn:aws:lambda:us-east-1:000000000000:function:auth/invocations"
}
