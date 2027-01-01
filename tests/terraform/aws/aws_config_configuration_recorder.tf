# verifies(L1): aws/config: PutConfigurationRecorder, DescribeConfigurationRecorders, DeleteConfigurationRecorder
# verifies(L1): aws/config: PutDeliveryChannel, DescribeDeliveryChannels, DeleteDeliveryChannel
# verifies(L1): aws/config: StartConfigurationRecorder, DescribeConfigurationRecorderStatus

resource "aws_iam_role" "config" {
  name = "mcle-tf-config"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "config.amazonaws.com" } }]
  })
}

resource "aws_s3_bucket" "config" {
  bucket        = "mcle-tf-config"
  force_destroy = true
}

resource "aws_config_configuration_recorder" "this" {
  name     = "mcle-tf"
  role_arn = aws_iam_role.config.arn

  recording_group {
    all_supported = true
  }
}

resource "aws_config_delivery_channel" "this" {
  name           = "mcle-tf"
  s3_bucket_name = aws_s3_bucket.config.bucket
  depends_on     = [aws_config_configuration_recorder.this]
}

resource "aws_config_configuration_recorder_status" "this" {
  name       = aws_config_configuration_recorder.this.name
  is_enabled = true
  depends_on = [aws_config_delivery_channel.this]
}
