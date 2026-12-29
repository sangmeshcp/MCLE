# verifies(L1): aws/ec2: CreateManagedPrefixList, DescribeManagedPrefixLists, GetManagedPrefixListEntries, DeleteManagedPrefixList

resource "aws_vpc" "v" {
  cidr_block = "10.40.0.0/16"
}

resource "aws_subnet" "s" {
  vpc_id     = aws_vpc.v.id
  cidr_block = "10.40.1.0/24"
}

resource "aws_ec2_managed_prefix_list" "this" {
  name           = "mcle-tf"
  address_family = "IPv4"
  max_entries    = 3

  entry {
    cidr        = "192.0.2.0/24"
    description = "office"
  }
}

resource "aws_security_group" "g" {
  name   = "mcle-tf-pl"
  vpc_id = aws_vpc.v.id

  ingress {
    from_port       = 443
    to_port         = 443
    protocol        = "tcp"
    prefix_list_ids = [aws_ec2_managed_prefix_list.this.id]
  }
}
