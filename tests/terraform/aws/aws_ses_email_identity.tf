# verifies(L1): aws/ses: DeleteIdentity, GetIdentityVerificationAttributes, VerifyEmailIdentity

resource "aws_ses_email_identity" "this" {
  email = "mcle-tf@example.com"
}
