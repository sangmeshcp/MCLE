# verifies(L1): aws/applicationautoscaling: RegisterScalableTarget, DescribeScalableTargets, DeregisterScalableTarget, ListTagsForResource, PutScheduledAction, DescribeScheduledActions, DeleteScheduledAction

resource "aws_dynamodb_table" "this" {
  name           = "mcle-scaling"
  billing_mode   = "PROVISIONED"
  read_capacity  = 5
  write_capacity = 5
  hash_key       = "id"

  attribute {
    name = "id"
    type = "S"
  }

  lifecycle {
    ignore_changes = [read_capacity, write_capacity]
  }
}

resource "aws_appautoscaling_target" "read" {
  service_namespace  = "dynamodb"
  resource_id        = "table/${aws_dynamodb_table.this.name}"
  scalable_dimension = "dynamodb:table:ReadCapacityUnits"
  min_capacity       = 5
  max_capacity       = 100
  tags               = { env = "test" }
}

resource "aws_appautoscaling_scheduled_action" "night" {
  name               = "scale-down-at-night"
  service_namespace  = aws_appautoscaling_target.read.service_namespace
  resource_id        = aws_appautoscaling_target.read.resource_id
  scalable_dimension = aws_appautoscaling_target.read.scalable_dimension
  schedule           = "cron(0 22 * * ? *)"

  scalable_target_action {
    min_capacity = 5
    max_capacity = 10
  }
}

output "target_arn" {
  value = aws_appautoscaling_target.read.arn
}
