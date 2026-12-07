# verifies(L1): aws/rds: CreateDBSubnetGroup, DescribeDBSubnetGroups, DeleteDBSubnetGroup

resource "aws_vpc" "v" {
  cidr_block = "10.33.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.33.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_subnet" "b" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.33.2.0/24"
  availability_zone = "us-east-1b"
}

resource "aws_db_subnet_group" "this" {
  name       = "mcle-tf-db-subnets"
  subnet_ids = [aws_subnet.a.id, aws_subnet.b.id]
  tags       = { env = "test" }
}
