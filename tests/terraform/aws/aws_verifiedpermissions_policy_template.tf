# verifies(L1): aws/verifiedpermissions: CreatePolicyTemplate, GetPolicyTemplate, DeletePolicyTemplate
resource "aws_verifiedpermissions_policy_store" "test" {
  validation_settings {
    mode = "OFF"
  }
}

resource "aws_verifiedpermissions_policy_template" "test" {
  policy_store_id = aws_verifiedpermissions_policy_store.test.policy_store_id
  description     = "t"
  statement       = "permit(principal == ?principal, action, resource == ?resource);"
}
