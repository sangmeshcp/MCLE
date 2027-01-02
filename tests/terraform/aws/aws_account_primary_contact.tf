# verifies(L2): aws/account: PutContactInformation, GetContactInformation

resource "aws_account_primary_contact" "this" {
  full_name      = "Example"
  address_line_1 = "1 Example Street"
  city           = "Example"
  postal_code    = "00000"
  country_code   = "US"
  phone_number   = "+1 555 0100"
}
