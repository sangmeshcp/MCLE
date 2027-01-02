# verifies(L1): aws/emr: CreateSecurityConfiguration, DescribeSecurityConfiguration, DeleteSecurityConfiguration
resource "aws_emr_security_configuration" "test" {
  name = "tf-emr-security"
  configuration = jsonencode({
    EncryptionConfiguration = {
      EnableInTransitEncryption = false
      EnableAtRestEncryption    = false
    }
  })
}
