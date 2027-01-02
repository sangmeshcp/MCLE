# verifies(L1): aws/verifiedpermissions: CreatePolicyStore, GetPolicyStore, DeletePolicyStore
resource "aws_verifiedpermissions_policy_store" "test" {
  description = "tf"

  validation_settings {
    mode = "OFF"
  }
}
