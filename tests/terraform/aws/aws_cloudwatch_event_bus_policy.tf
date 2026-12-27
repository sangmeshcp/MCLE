# verifies(L1): aws/events: PutPermission, RemovePermission, DescribeEventBus

resource "aws_cloudwatch_event_bus" "b" {
  name = "mcle-tf-policy-bus"
}

resource "aws_cloudwatch_event_bus_policy" "this" {
  event_bus_name = aws_cloudwatch_event_bus.b.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Sid       = "other"
      Effect    = "Allow"
      Principal = { AWS = "arn:aws:iam::111122223333:root" }
      Action    = "events:PutEvents"
      Resource  = aws_cloudwatch_event_bus.b.arn
    }]
  })
}
