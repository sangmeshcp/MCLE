# verifies(L1): aws/verifiedpermissions: CreateIdentitySource, GetIdentitySource, DeleteIdentitySource
resource "aws_cognito_user_pool" "test" {
  name = "tf-avp"
}

resource "aws_cognito_user_pool_client" "test" {
  name         = "web"
  user_pool_id = aws_cognito_user_pool.test.id
}

resource "aws_verifiedpermissions_policy_store" "test" {
  validation_settings {
    mode = "OFF"
  }
}

resource "aws_verifiedpermissions_identity_source" "test" {
  policy_store_id       = aws_verifiedpermissions_policy_store.test.policy_store_id
  principal_entity_type = "App::User"

  configuration {
    cognito_user_pool_configuration {
      user_pool_arn = aws_cognito_user_pool.test.arn
      client_ids    = [aws_cognito_user_pool_client.test.id]

      group_configuration {
        group_entity_type = "App::Group"
      }
    }
  }
}
