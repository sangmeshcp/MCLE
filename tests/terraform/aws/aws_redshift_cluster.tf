# verifies(L1): aws/redshift: CreateCluster, DescribeClusters, DeleteCluster, CreateClusterSubnetGroup, DescribeClusterSubnetGroups, DeleteClusterSubnetGroup, CreateClusterParameterGroup, DescribeClusterParameterGroups, DescribeClusterParameters, ModifyClusterParameterGroup, DeleteClusterParameterGroup

resource "aws_redshift_subnet_group" "this" {
  name       = "mcle-tf-subnets"
  subnet_ids = ["subnet-11111111", "subnet-22222222"]
  tags       = { env = "test" }
}

resource "aws_redshift_parameter_group" "this" {
  name   = "mcle-tf-parameters"
  family = "redshift-2.0"

  parameter {
    name  = "require_ssl"
    value = "true"
  }
}

resource "aws_iam_role" "this" {
  name = "mcle-tf-redshift"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Action    = "sts:AssumeRole"
      Principal = { Service = "redshift.amazonaws.com" }
    }]
  })
}

resource "aws_redshift_cluster" "this" {
  cluster_identifier           = "mcle-tf-cluster"
  database_name                = "app"
  master_username              = "admin"
  master_password              = "Not-a-real-passw0rd"
  node_type                    = "ra3.xlplus"
  cluster_subnet_group_name    = aws_redshift_subnet_group.this.name
  cluster_parameter_group_name = aws_redshift_parameter_group.this.name
  iam_roles                    = [aws_iam_role.this.arn]
  encrypted                    = true # the AWS default, which provider 5.x takes to be false
  skip_final_snapshot          = true
  tags                         = { env = "test" }
}
