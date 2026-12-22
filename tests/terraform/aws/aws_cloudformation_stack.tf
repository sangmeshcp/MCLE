# verifies(L1): aws/cloudformation: CreateStack, DescribeStacks, GetTemplate, DeleteStack

resource "aws_cloudformation_stack" "this" {
  name = "mcle-tf-stack"
  parameters = {
    QueueName = "mcle-tf-stack-queue"
  }
  template_body = jsonencode({
    Parameters = { QueueName = { Type = "String" } }
    Resources = {
      Queue = {
        Type       = "AWS::SQS::Queue"
        Properties = { QueueName = { Ref = "QueueName" }, VisibilityTimeout = 60 }
      }
      Topic = { Type = "AWS::SNS::Topic" }
    }
    Outputs = { QueueUrl = { Value = { Ref = "Queue" } } }
  })
  tags = { env = "test" }
}

output "queue_url" {
  value = aws_cloudformation_stack.this.outputs["QueueUrl"]
}
