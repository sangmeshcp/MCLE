# verifies(L1): aws/scheduler: CreateScheduleGroup, GetScheduleGroup, DeleteScheduleGroup, ListTagsForResource

resource "aws_scheduler_schedule_group" "this" {
  name = "mcle-tf-group"
  tags = { env = "test" }
}
