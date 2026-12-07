# verifies(L1): aws/ec2: DescribeSubnets

resource "aws_vpc" "v" {
  cidr_block = "10.30.0.0/16"
  tags       = { Name = "mcle-tf-subnets" }
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.30.1.0/24"
  availability_zone = "us-east-1a"
  tags              = { tier = "private" }
}

resource "aws_subnet" "b" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.30.2.0/24"
  availability_zone = "us-east-1b"
  tags              = { tier = "public" }
}

data "aws_subnets" "private" {
  filter {
    name   = "vpc-id"
    values = [aws_vpc.v.id]
  }
  tags       = { tier = "private" }
  depends_on = [aws_subnet.a, aws_subnet.b]
}

output "private_subnets" {
  value = data.aws_subnets.private.ids
}
