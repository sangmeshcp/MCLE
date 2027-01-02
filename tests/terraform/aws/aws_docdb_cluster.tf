# verifies(L1): aws/rds: CreateDBCluster, DescribeDBClusters, DeleteDBCluster, CreateDBInstance, CreateDBSubnetGroup, CreateDBClusterParameterGroup

resource "aws_vpc" "docdb" {
  cidr_block = "10.40.0.0/16"
}

resource "aws_subnet" "docdb" {
  count             = 2
  vpc_id            = aws_vpc.docdb.id
  cidr_block        = "10.40.${count.index}.0/24"
  availability_zone = "us-east-1${["a", "b"][count.index]}"
}

resource "aws_docdb_subnet_group" "this" {
  name       = "mcle-tf-docdb"
  subnet_ids = aws_subnet.docdb[*].id
  tags       = { env = "test" }
}

resource "aws_docdb_cluster_parameter_group" "this" {
  family = "docdb5.0"
  name   = "mcle-tf-docdb"

  parameter {
    name  = "tls"
    value = "disabled"
  }
}

resource "aws_docdb_cluster" "this" {
  cluster_identifier              = "mcle-tf-docdb"
  engine                          = "docdb"
  engine_version                  = "5.0.0"
  master_username                 = "app"
  master_password                 = "terraform-password-1"
  db_subnet_group_name            = aws_docdb_subnet_group.this.name
  db_cluster_parameter_group_name = aws_docdb_cluster_parameter_group.this.name
  skip_final_snapshot             = true
  tags                            = { env = "test" }
}

resource "aws_docdb_cluster_instance" "this" {
  identifier         = "mcle-tf-docdb-1"
  cluster_identifier = aws_docdb_cluster.this.id
  instance_class     = "db.t3.medium"
}
