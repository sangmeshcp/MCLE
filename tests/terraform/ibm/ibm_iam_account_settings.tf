# verifies(L1): ibm/iamidentity: get_account_settings, update_account_settings

resource "ibm_iam_account_settings" "test" {
  mfa                           = "TOTP"
  session_expiration_in_seconds = "3600"
}
