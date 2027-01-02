# verifies(L1): aws/mediaconvert: CreateQueue, GetQueue, DeleteQueue, ListTagsForResource
resource "aws_media_convert_queue" "test" {
  name        = "tf-batch"
  description = "records only"

  tags = {
    team = "a"
  }
}
