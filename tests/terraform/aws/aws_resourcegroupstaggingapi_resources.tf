# verifies(L1): aws/tagging: GetResources

resource "aws_scheduler_schedule_group" "this" {
  name = "mcle-tf-tagged"
  tags = {
    mcle = "tagged"
  }
}

data "aws_resourcegroupstaggingapi_resources" "this" {
  resource_type_filters = ["scheduler"]

  tag_filter {
    key    = "mcle"
    values = ["tagged"]
  }

  depends_on = [aws_scheduler_schedule_group.this]
}

check "listed" {
  assert {
    condition     = length(data.aws_resourcegroupstaggingapi_resources.this.resource_tag_mapping_list) == 1
    error_message = "the tagged schedule group is not listed"
  }
}
