# verifies(L1): aws/dms: CreateReplicationTask, DescribeReplicationTasks, DeleteReplicationTask
resource "aws_dms_endpoint" "source" {
  endpoint_id   = "tf-source-task"
  endpoint_type = "source"
  engine_name   = "mysql"
  server_name   = "source.example.com"
  port          = 3306
  username      = "admin"
  password      = "not-a-real-password"
}

resource "aws_dms_endpoint" "target" {
  endpoint_id   = "tf-target-task"
  endpoint_type = "target"
  engine_name   = "postgres"
  server_name   = "target.example.com"
  port          = 5432
  database_name = "app"
  username      = "admin"
  password      = "not-a-real-password"
}

resource "aws_dms_replication_instance" "test" {
  replication_instance_id    = "tf-task-mover"
  replication_instance_class = "dms.t3.micro"
}

resource "aws_dms_replication_task" "test" {
  replication_task_id      = "tf-copy"
  migration_type           = "full-load"
  replication_instance_arn = aws_dms_replication_instance.test.replication_instance_arn
  source_endpoint_arn      = aws_dms_endpoint.source.endpoint_arn
  target_endpoint_arn      = aws_dms_endpoint.target.endpoint_arn
  table_mappings           = jsonencode({ rules = [] })
}
