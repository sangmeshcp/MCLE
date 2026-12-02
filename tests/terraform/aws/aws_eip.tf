resource "aws_eip" "this" {
  domain = "vpc"
  tags   = { Name = "mcle-tf-eip" }
}
