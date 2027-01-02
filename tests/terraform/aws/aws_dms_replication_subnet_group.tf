# verifies(L1): aws/dms: CreateReplicationSubnetGroup, DescribeReplicationSubnetGroups
resource "aws_vpc" "test" {
  cidr_block = "10.20.0.0/16"
}

resource "aws_subnet" "test" {
  count             = 2
  vpc_id            = aws_vpc.test.id
  cidr_block        = "10.20.${count.index}.0/24"
  availability_zone = "us-east-1${["a", "b"][count.index]}"
}

resource "aws_dms_replication_subnet_group" "test" {
  replication_subnet_group_id          = "tf-net"
  replication_subnet_group_description = "terraform"
  subnet_ids                           = aws_subnet.test[*].id
}
