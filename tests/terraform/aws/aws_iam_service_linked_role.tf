# verifies(L1): aws/iam: CreateServiceLinkedRole, DeleteServiceLinkedRole, GetServiceLinkedRoleDeletionStatus

resource "aws_iam_service_linked_role" "this" {
  aws_service_name = "elasticbeanstalk.amazonaws.com"
}
