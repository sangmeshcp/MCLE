# verifies(L1): aws/ec2: ImportKeyPair, DescribeKeyPairs, DeleteKeyPair

# A public key of repeated bytes: the shape of an ED25519 key, not a usable one.
resource "aws_key_pair" "this" {
  key_name   = "mcle-tf-key"
  public_key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGtra2tra2tra2tra2tra2tra2tra2tra2tra2tra2tra2tr test@example"
  tags       = { team = "a" }
}
