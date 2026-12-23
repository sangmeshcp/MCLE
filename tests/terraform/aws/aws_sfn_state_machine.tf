# verifies(L1): aws/sfn: CreateStateMachine, DescribeStateMachine, DeleteStateMachine, ListTagsForResource

resource "aws_sfn_state_machine" "this" {
  name     = "mcle-tf-machine"
  role_arn = "arn:aws:iam::000000000000:role/states"
  definition = jsonencode({
    StartAt = "Wait"
    States = {
      Wait = { Type = "Wait", Seconds = 1, Next = "Done" }
      Done = { Type = "Succeed" }
    }
  })
  tags = { env = "test" }
}
