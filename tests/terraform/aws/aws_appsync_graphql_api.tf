# verifies(L1): aws/appsync: CreateGraphqlApi, GetGraphqlApi, DeleteGraphqlApi, StartSchemaCreation
# verifies(L1): aws/appsync: CreateApiKey, ListApiKeys, DeleteApiKey
resource "aws_appsync_graphql_api" "test" {
  name                = "tf-api"
  authentication_type = "API_KEY"

  additional_authentication_provider {
    authentication_type = "AWS_IAM"
  }

  schema = <<-SCHEMA
    type Query { note(id: ID!): String }
  SCHEMA

  tags = { env = "test" }
}

resource "aws_appsync_api_key" "test" {
  api_id      = aws_appsync_graphql_api.test.id
  description = "tf"
}
