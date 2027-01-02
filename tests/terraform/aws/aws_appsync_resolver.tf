# verifies(L1): aws/appsync: CreateDataSource, GetDataSource, DeleteDataSource
# verifies(L1): aws/appsync: CreateFunction, GetFunction, DeleteFunction
# verifies(L1): aws/appsync: CreateResolver, GetResolver, DeleteResolver
resource "aws_appsync_graphql_api" "test" {
  name                = "tf-resolvers"
  authentication_type = "API_KEY"
  schema              = "type Query { a: String b: String }"
}

resource "aws_appsync_datasource" "test" {
  api_id = aws_appsync_graphql_api.test.id
  name   = "local"
  type   = "NONE"
}

locals {
  code = <<-JS
    export function request(ctx) { return { payload: 'x' }; }
    export function response(ctx) { return ctx.result; }
  JS
}

resource "aws_appsync_resolver" "unit" {
  api_id      = aws_appsync_graphql_api.test.id
  type        = "Query"
  field       = "a"
  data_source = aws_appsync_datasource.test.name
  code        = local.code

  runtime {
    name            = "APPSYNC_JS"
    runtime_version = "1.0.0"
  }
}

resource "aws_appsync_function" "test" {
  api_id      = aws_appsync_graphql_api.test.id
  name        = "step"
  data_source = aws_appsync_datasource.test.name
  code        = local.code

  runtime {
    name            = "APPSYNC_JS"
    runtime_version = "1.0.0"
  }
}

resource "aws_appsync_resolver" "pipeline" {
  api_id = aws_appsync_graphql_api.test.id
  type   = "Query"
  field  = "b"
  kind   = "PIPELINE"
  code   = local.code

  runtime {
    name            = "APPSYNC_JS"
    runtime_version = "1.0.0"
  }

  pipeline_config {
    functions = [aws_appsync_function.test.function_id]
  }
}
