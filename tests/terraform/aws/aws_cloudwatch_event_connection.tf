# verifies(L1): aws/events: CreateConnection, DescribeConnection, DeleteConnection

resource "aws_cloudwatch_event_connection" "this" {
  name               = "mcle-tf-connection"
  authorization_type = "API_KEY"
  auth_parameters {
    api_key {
      key   = "x-api-key"
      value = "local-only"
    }
  }
}
