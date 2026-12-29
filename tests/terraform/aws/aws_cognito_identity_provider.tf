# verifies(L1): aws/cognitoidp: CreateIdentityProvider, DescribeIdentityProvider, DeleteIdentityProvider, SetUICustomization, GetUICustomization
# verifies(L1): aws/cognitoidentity: SetPrincipalTagAttributeMap, GetPrincipalTagAttributeMap

resource "aws_cognito_user_pool" "this" {
  name = "mcle-tf-idp"
}

resource "aws_cognito_identity_provider" "this" {
  user_pool_id  = aws_cognito_user_pool.this.id
  provider_name = "Google"
  provider_type = "Google"
  provider_details = {
    authorize_scopes = "email"
    client_id        = "x"
    client_secret    = "y"
  }
  attribute_mapping = { email = "email" }
  lifecycle {
    ignore_changes = [provider_details]
  }
}

resource "aws_cognito_user_pool_client" "this" {
  name                         = "c"
  user_pool_id                 = aws_cognito_user_pool.this.id
  supported_identity_providers = ["COGNITO", aws_cognito_identity_provider.this.provider_name]
}

resource "aws_cognito_user_pool_ui_customization" "this" {
  user_pool_id = aws_cognito_user_pool.this.id
  css          = ".label-customizable {font-weight: 400;}"
}

resource "aws_cognito_identity_pool" "this" {
  identity_pool_name               = "mcle tf tags"
  allow_unauthenticated_identities = true
  cognito_identity_providers {
    client_id     = aws_cognito_user_pool_client.this.id
    provider_name = aws_cognito_user_pool.this.endpoint
  }
}

resource "aws_cognito_identity_pool_provider_principal_tag" "this" {
  identity_pool_id       = aws_cognito_identity_pool.this.id
  identity_provider_name = aws_cognito_user_pool.this.endpoint
  use_defaults           = true
}
