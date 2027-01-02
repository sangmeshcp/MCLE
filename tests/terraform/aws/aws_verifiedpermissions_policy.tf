# verifies(L1): aws/verifiedpermissions: CreatePolicy, GetPolicy, DeletePolicy
resource "aws_verifiedpermissions_policy_store" "test" {
  validation_settings {
    mode = "OFF"
  }
}

resource "aws_verifiedpermissions_policy" "test" {
  policy_store_id = aws_verifiedpermissions_policy_store.test.policy_store_id

  definition {
    static {
      description = "view"
      statement   = "permit(principal, action == Action::\"view\", resource);"
    }
  }
}
