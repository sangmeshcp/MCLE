# verifies(L1): aws/dms: CreateEndpoint, DescribeEndpoints, DeleteEndpoint
resource "aws_dms_endpoint" "source" {
  endpoint_id   = "tf-source-ep"
  endpoint_type = "source"
  engine_name   = "mysql"
  server_name   = "source.example.com"
  port          = 3306
  username      = "admin"
  password      = "not-a-real-password"
}

resource "aws_dms_endpoint" "target" {
  endpoint_id   = "tf-target-ep"
  endpoint_type = "target"
  engine_name   = "postgres"
  server_name   = "target.example.com"
  port          = 5432
  database_name = "app"
  username      = "admin"
  password      = "not-a-real-password"
}
