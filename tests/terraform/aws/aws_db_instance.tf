# verifies(L1): aws/rds: CreateDBInstance, DescribeDBInstances, DeleteDBInstance

resource "aws_vpc" "v" {
  cidr_block = "10.34.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.34.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_subnet" "b" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.34.2.0/24"
  availability_zone = "us-east-1b"
}

resource "aws_db_subnet_group" "this" {
  name       = "mcle-tf-dbi-subnets"
  subnet_ids = [aws_subnet.a.id, aws_subnet.b.id]
}

resource "aws_db_parameter_group" "this" {
  name   = "mcle-tf-dbi-pg"
  family = "postgres16"
}

resource "aws_db_instance" "this" {
  identifier              = "mcle-tf-db"
  engine                  = "postgres"
  engine_version          = "16.3"
  instance_class          = "db.t3.micro"
  allocated_storage       = 20
  db_name                 = "app"
  username                = "app"
  password                = "password123"
  db_subnet_group_name    = aws_db_subnet_group.this.name
  parameter_group_name    = aws_db_parameter_group.this.name
  skip_final_snapshot     = true
  backup_retention_period = 0
  tags                    = { env = "test" }
}

output "endpoint" {
  value = aws_db_instance.this.endpoint
}
