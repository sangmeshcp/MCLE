# verifies(L1): aws/ec2: AllocateAddress, DescribeAddresses, DescribeAddressesAttribute, ReleaseAddress

resource "aws_eip" "this" {
  domain = "vpc"
  tags   = { Name = "mcle-tf-eip" }
}
