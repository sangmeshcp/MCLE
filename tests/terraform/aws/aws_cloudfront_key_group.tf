# verifies(L1): aws/cloudfront: CreatePublicKey, GetPublicKey, DeletePublicKey, CreateKeyGroup, GetKeyGroup, DeleteKeyGroup

resource "aws_cloudfront_public_key" "this" {
  name        = "mcle-tf"
  encoded_key = "-----BEGIN PUBLIC KEY-----\nMIIB\n-----END PUBLIC KEY-----\n"
}

resource "aws_cloudfront_key_group" "this" {
  name  = "mcle-tf"
  items = [aws_cloudfront_public_key.this.id]
}
