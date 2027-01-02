# verifies(L1): aws/acm-pca: CreateCertificateAuthority, DescribeCertificateAuthority, GetCertificateAuthorityCsr, ListTags, UpdateCertificateAuthority, DeleteCertificateAuthority
resource "aws_acmpca_certificate_authority" "test" {
  type = "ROOT"

  certificate_authority_configuration {
    key_algorithm     = "RSA_2048"
    signing_algorithm = "SHA256WITHRSA"

    subject {
      common_name  = "tf.example.com"
      organization = "Example"
    }
  }

  permanent_deletion_time_in_days = 7
  tags                            = { team = "a" }
}
