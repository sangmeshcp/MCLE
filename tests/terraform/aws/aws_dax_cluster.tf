# verifies(L1): aws/dax: CreateCluster, DescribeClusters, DeleteCluster, CreateSubnetGroup, DescribeSubnetGroups, DeleteSubnetGroup, CreateParameterGroup, DescribeParameterGroups, DeleteParameterGroup

resource "aws_vpc" "v" {
  cidr_block = "10.35.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.35.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_iam_role" "dax" {
  name = "mcle-tf-dax"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "dax.amazonaws.com" } }]
  })
}

resource "aws_dax_subnet_group" "this" {
  name       = "mcle-tf-dax-subnets"
  subnet_ids = [aws_subnet.a.id]
}

resource "aws_dax_parameter_group" "this" {
  name = "mcle-tf-dax-params"

  parameters {
    name  = "query-ttl-millis"
    value = "100000"
  }

  parameters {
    name  = "record-ttl-millis"
    value = "100000"
  }
}

resource "aws_dax_cluster" "this" {
  cluster_name         = "mcle-tf-dax"
  iam_role_arn         = aws_iam_role.dax.arn
  node_type            = "dax.t3.small"
  replication_factor   = 1
  subnet_group_name    = aws_dax_subnet_group.this.name
  parameter_group_name = aws_dax_parameter_group.this.name

  server_side_encryption {
    enabled = true
  }

  tags = { env = "test" }
}
