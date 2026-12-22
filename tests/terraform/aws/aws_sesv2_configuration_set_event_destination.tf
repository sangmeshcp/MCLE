# verifies(L1): aws/sesv2: CreateConfigurationSetEventDestination, GetConfigurationSetEventDestinations

resource "aws_sesv2_configuration_set" "this" {
  configuration_set_name = "mcle-tf-events"
}

resource "aws_sns_topic" "this" {
  name = "mcle-tf-mail-events"
}

resource "aws_sesv2_configuration_set_event_destination" "this" {
  configuration_set_name = aws_sesv2_configuration_set.this.configuration_set_name
  event_destination_name = "sns"

  event_destination {
    enabled              = true
    matching_event_types = ["BOUNCE", "COMPLAINT"]
    sns_destination {
      topic_arn = aws_sns_topic.this.arn
    }
  }
}
