# verifies(L1): aws/apigateway: CreateApiKey, GetApiKey, DeleteApiKey

resource "aws_api_gateway_api_key" "this" {
  name = "mcle-tf-api-key"
}
