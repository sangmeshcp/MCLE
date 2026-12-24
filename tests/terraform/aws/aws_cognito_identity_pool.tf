# verifies(L1): aws/cognitoidentity: CreateIdentityPool, DescribeIdentityPool, DeleteIdentityPool

resource "aws_cognito_identity_pool" "this" {
  identity_pool_name               = "mcle tf identities"
  allow_unauthenticated_identities = true
}
