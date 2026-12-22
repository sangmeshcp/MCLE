# verifies(L1): aws/apigateway: CreateRestApi, DeleteRestApi, GetRestApi, GetResources

resource "aws_api_gateway_rest_api" "this" {
  name        = "mcle-tf-rest-api"
  description = "REST"

  endpoint_configuration {
    types = ["REGIONAL"]
  }

  tags = {
    env = "test"
  }
}
