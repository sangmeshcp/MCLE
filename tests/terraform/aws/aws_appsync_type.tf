# verifies(L1): aws/appsync: CreateType, GetType, DeleteType
resource "aws_appsync_graphql_api" "test" {
  name                = "tf-types"
  authentication_type = "AWS_IAM"
}

resource "aws_appsync_type" "test" {
  api_id     = aws_appsync_graphql_api.test.id
  format     = "SDL"
  definition = "type Query { a: String }"
}
