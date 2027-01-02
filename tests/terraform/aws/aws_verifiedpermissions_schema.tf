# verifies(L1): aws/verifiedpermissions: PutSchema, GetSchema
resource "aws_verifiedpermissions_policy_store" "test" {
  validation_settings {
    mode = "STRICT"
  }
}

resource "aws_verifiedpermissions_schema" "test" {
  policy_store_id = aws_verifiedpermissions_policy_store.test.policy_store_id

  definition {
    value = jsonencode({
      App = {
        entityTypes = { User = {} }
        actions     = { view = {} }
      }
    })
  }
}
