# verifies(L1): aws/iam: UpdateAccountPasswordPolicy, GetAccountPasswordPolicy, DeleteAccountPasswordPolicy

resource "aws_iam_account_password_policy" "this" {
  minimum_password_length = 14
  require_symbols         = true
}
