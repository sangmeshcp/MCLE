# verifies(L1): aws/logs: PutDeliverySource, GetDeliverySource, DeleteDeliverySource, PutDeliveryDestination, GetDeliveryDestination, DeleteDeliveryDestination, CreateDelivery, GetDelivery, DeleteDelivery

data "aws_caller_identity" "current" {}

resource "aws_cloudwatch_log_group" "dest" {
  name = "/mcle/tf/delivery"
}

resource "aws_cloudwatch_log_delivery_source" "this" {
  name         = "mcle-tf-source"
  log_type     = "APPLICATION_LOGS"
  resource_arn = "arn:aws:bedrock:us-east-1:${data.aws_caller_identity.current.account_id}:knowledge-base/KB12345678"
}

resource "aws_cloudwatch_log_delivery_destination" "this" {
  name          = "mcle-tf-destination"
  output_format = "json"

  delivery_destination_configuration {
    destination_resource_arn = aws_cloudwatch_log_group.dest.arn
  }
}

resource "aws_cloudwatch_log_delivery" "this" {
  delivery_source_name     = aws_cloudwatch_log_delivery_source.this.name
  delivery_destination_arn = aws_cloudwatch_log_delivery_destination.this.arn
  field_delimiter          = ","
}
