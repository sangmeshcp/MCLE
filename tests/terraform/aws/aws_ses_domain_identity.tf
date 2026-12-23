# verifies(L1): aws/ses: DeleteIdentity, GetIdentityVerificationAttributes, VerifyDomainIdentity

resource "aws_ses_domain_identity" "this" {
  domain = "mcle-tf.example.com"
}
