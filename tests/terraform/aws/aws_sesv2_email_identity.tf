# verifies(L1): aws/sesv2: CreateEmailIdentity, DeleteEmailIdentity, GetEmailIdentity

resource "aws_sesv2_email_identity" "this" {
  email_identity = "mcle-tfv2@example.com"
  tags = {
    env = "test"
  }
}
