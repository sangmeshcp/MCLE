# verifies(L1): aws/dms: CreateReplicationConfig, DescribeReplicationConfigs, DeleteReplicationConfig
resource "aws_vpc" "test" {
  cidr_block = "10.21.0.0/16"
}

resource "aws_subnet" "test" {
  count             = 2
  vpc_id            = aws_vpc.test.id
  cidr_block        = "10.21.${count.index}.0/24"
  availability_zone = "us-east-1${["a", "b"][count.index]}"
}

resource "aws_dms_replication_subnet_group" "test" {
  replication_subnet_group_id          = "tf-config-net"
  replication_subnet_group_description = "terraform"
  subnet_ids                           = aws_subnet.test[*].id
}

resource "aws_dms_endpoint" "source" {
  endpoint_id   = "tf-source-config"
  endpoint_type = "source"
  engine_name   = "mysql"
  server_name   = "source.example.com"
  port          = 3306
  username      = "admin"
  password      = "not-a-real-password"
}

resource "aws_dms_endpoint" "target" {
  endpoint_id   = "tf-target-config"
  endpoint_type = "target"
  engine_name   = "postgres"
  server_name   = "target.example.com"
  port          = 5432
  database_name = "app"
  username      = "admin"
  password      = "not-a-real-password"
}

resource "aws_dms_replication_config" "test" {
  replication_config_identifier = "tf-serverless"
  replication_type              = "full-load"
  source_endpoint_arn           = aws_dms_endpoint.source.endpoint_arn
  target_endpoint_arn           = aws_dms_endpoint.target.endpoint_arn
  table_mappings                = jsonencode({ rules = [] })

  compute_config {
    max_capacity_units          = "4"
    replication_subnet_group_id = aws_dms_replication_subnet_group.test.replication_subnet_group_id
  }
}
