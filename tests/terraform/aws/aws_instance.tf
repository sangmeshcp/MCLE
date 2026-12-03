# verifies(L1): aws/ec2: CreateSubnet, CreateVpc, DeleteSubnet, DeleteVpc, DescribeInstanceAttribute, DescribeInstanceCreditSpecifications, DescribeInstanceTypes, DescribeInstances, DescribeNetworkAcls, DescribeNetworkInterfaces, DescribeRouteTables, DescribeSecurityGroups, DescribeSubnets, DescribeTags, DescribeVolumes, DescribeVpcAttribute, DescribeVpcs, RunInstances, TerminateInstances

resource "aws_vpc" "v" {
  cidr_block = "10.30.0.0/16"
}

resource "aws_subnet" "s" {
  vpc_id     = aws_vpc.v.id
  cidr_block = "10.30.1.0/24"
}

resource "aws_instance" "this" {
  ami           = "ami-0abcdef1234567890"
  instance_type = "t3.micro"
  subnet_id     = aws_subnet.s.id
  tags          = { Name = "mcle-tf-instance" }
}
