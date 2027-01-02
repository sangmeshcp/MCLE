# verifies(L2): aws/account: PutAlternateContact, GetAlternateContact, DeleteAlternateContact

resource "aws_account_alternate_contact" "this" {
  alternate_contact_type = "OPERATIONS"
  name                   = "Example"
  title                  = "Example"
  email_address          = "ops@example.com"
  phone_number           = "+1 555 0100"
}
