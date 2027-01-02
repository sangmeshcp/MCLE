# verifies(L2): aws/iot: CreateTopicRule, GetTopicRule, DeleteTopicRule, DescribeEndpoint

resource "aws_sqs_queue" "this" {
  name = "mcle-tf-rule"
}

resource "aws_iot_topic_rule" "this" {
  name        = "mcle_tf_rule"
  enabled     = true
  sql         = "SELECT * FROM 'sensors/+'"
  sql_version = "2016-03-23"
  sqs {
    queue_url  = aws_sqs_queue.this.url
    role_arn   = "arn:aws:iam::000000000000:role/rules"
    use_base64 = false
  }
  tags = { env = "test" }
}

data "aws_iot_endpoint" "this" {
  endpoint_type = "iot:Data-ATS"
}
