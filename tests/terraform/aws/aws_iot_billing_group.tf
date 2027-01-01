# verifies(L2): aws/iot: CreateBillingGroup, DescribeBillingGroup, DeleteBillingGroup

resource "aws_iot_billing_group" "this" {
  name = "mcle-tf-billing"
  properties {
    description = "terraform"
  }
}
