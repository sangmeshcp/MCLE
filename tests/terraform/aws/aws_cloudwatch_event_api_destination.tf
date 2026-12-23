# verifies(L1): aws/events: CreateApiDestination, DescribeApiDestination, DeleteApiDestination

resource "aws_cloudwatch_event_connection" "this" {
  name               = "mcle-tf-destination-connection"
  authorization_type = "BASIC"
  auth_parameters {
    basic {
      username = "user"
      password = "local-only"
    }
  }
}

resource "aws_cloudwatch_event_api_destination" "this" {
  name                = "mcle-tf-destination"
  connection_arn      = aws_cloudwatch_event_connection.this.arn
  invocation_endpoint = "http://127.0.0.1:8080/hook"
  http_method         = "POST"
}
