# verifies(L1): aws/rds: CreateDBCluster, DescribeDBClusters, DeleteDBCluster, CreateDBInstance, CreateDBClusterEndpoint, CreateDBParameterGroup

resource "aws_neptune_cluster_parameter_group" "this" {
  family = "neptune1.3"
  name   = "mcle-tf-neptune-cluster"

  parameter {
    name  = "neptune_enable_audit_log"
    value = "1"
  }
}

resource "aws_neptune_parameter_group" "this" {
  family = "neptune1.3"
  name   = "mcle-tf-neptune"

  parameter {
    name  = "neptune_query_timeout"
    value = "25"
  }
}

resource "aws_neptune_cluster" "this" {
  cluster_identifier                   = "mcle-tf-neptune"
  engine                               = "neptune"
  engine_version                       = "1.3.5.0"
  neptune_cluster_parameter_group_name = aws_neptune_cluster_parameter_group.this.name
  skip_final_snapshot                  = true
  tags                                 = { env = "test" }
}

resource "aws_neptune_cluster_instance" "this" {
  identifier                   = "mcle-tf-neptune-1"
  cluster_identifier           = aws_neptune_cluster.this.id
  instance_class               = "db.t3.medium"
  neptune_parameter_group_name = aws_neptune_parameter_group.this.name
}

resource "aws_neptune_cluster_endpoint" "this" {
  cluster_identifier          = aws_neptune_cluster.this.id
  cluster_endpoint_identifier = "mcle-tf-writes"
  endpoint_type               = "WRITER"
  depends_on                  = [aws_neptune_cluster_instance.this]
}
