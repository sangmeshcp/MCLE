# verifies(L1): aws/elbv2: CreateTrustStore, DescribeTrustStores, DeleteTrustStore

resource "aws_s3_bucket" "ca" {
  bucket = "mcle-tf-trust"
}

resource "aws_s3_object" "ca" {
  bucket  = aws_s3_bucket.ca.id
  key     = "ca.pem"
  content = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n"
}

resource "aws_lb_trust_store" "this" {
  name                             = "mcle-tf-trust"
  ca_certificates_bundle_s3_bucket = aws_s3_bucket.ca.id
  ca_certificates_bundle_s3_key    = aws_s3_object.ca.key
}
