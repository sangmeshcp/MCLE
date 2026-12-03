# verifies(L1): aws/sns: CreateTopic, DeleteTopic, GetTopicAttributes, ListTagsForResource, SetTopicAttributes

resource "aws_sns_topic" "this" {
  name = "mcle-tf-topic"
}
