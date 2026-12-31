# verifies(L1): aws/xray: PutEncryptionConfig, GetEncryptionConfig

resource "aws_xray_encryption_config" "this" {
  type = "NONE"
}
