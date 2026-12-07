# verifies(L1): aws/elasticache: CreateCacheSubnetGroup, DescribeCacheSubnetGroups, DeleteCacheSubnetGroup

resource "aws_vpc" "v" {
  cidr_block = "10.32.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.32.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_subnet" "b" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.32.2.0/24"
  availability_zone = "us-east-1b"
}

resource "aws_elasticache_subnet_group" "this" {
  name       = "mcle-tf-cache-subnets"
  subnet_ids = [aws_subnet.a.id, aws_subnet.b.id]
  tags       = { env = "test" }
}
