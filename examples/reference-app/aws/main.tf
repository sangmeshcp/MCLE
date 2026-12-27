terraform {
  required_providers {
    aws     = { source = "hashicorp/aws", version = "~> 6.0" }
    archive = { source = "hashicorp/archive", version = "~> 2.0" }
  }
}

provider "aws" {
  region = var.region
}

variable "region" { default = "us-east-1" }
variable "name" { default = "refapp" }

# The database login. The runner sets these to the external server's.
variable "db_username" { default = "refapp" }
variable "db_password" {
  default   = "change-me-locally"
  sensitive = true
}
variable "db_name" { default = "refapp" }

data "aws_caller_identity" "me" {}

# --- configuration and secrets -------------------------------------------

resource "aws_ssm_parameter" "config" {
  name  = "/${var.name}/config"
  type  = "String"
  value = jsonencode({ currency = "EUR", metric_namespace = var.name })
}

resource "aws_secretsmanager_secret" "api_token" {
  name                    = "${var.name}/api-token"
  recovery_window_in_days = 0
}

resource "random_password" "api_token" {
  length  = 32
  special = false
}

resource "aws_secretsmanager_secret_version" "api_token" {
  secret_id     = aws_secretsmanager_secret.api_token.id
  secret_string = random_password.api_token.result
}

resource "aws_secretsmanager_secret" "db" {
  name                    = "${var.name}/db"
  recovery_window_in_days = 0
}

resource "aws_secretsmanager_secret_version" "db" {
  secret_id = aws_secretsmanager_secret.db.id
  secret_string = jsonencode({
    host     = aws_db_instance.orders.address
    port     = aws_db_instance.orders.port
    dbname   = var.db_name
    username = var.db_username
    password = var.db_password
  })
}

# --- network for MSK and RDS ---------------------------------------------

resource "aws_vpc" "main" { cidr_block = "10.0.0.0/16" }

resource "aws_subnet" "private" {
  count             = 2
  vpc_id            = aws_vpc.main.id
  cidr_block        = "10.0.${count.index}.0/24"
  availability_zone = "${var.region}${element(["a", "b"], count.index)}"
}

resource "aws_security_group" "data" {
  name   = "${var.name}-data"
  vpc_id = aws_vpc.main.id

  ingress {
    from_port   = 9092
    to_port     = 9092
    protocol    = "tcp"
    cidr_blocks = [aws_vpc.main.cidr_block]
  }
  ingress {
    from_port   = 5432
    to_port     = 5432
    protocol    = "tcp"
    cidr_blocks = [aws_vpc.main.cidr_block]
  }
}

# --- storage, queue and the object event ---------------------------------

resource "aws_s3_bucket" "orders" {
  bucket        = "${var.name}-orders-${data.aws_caller_identity.me.account_id}"
  force_destroy = true
}

resource "aws_sqs_queue" "orders" {
  name = "${var.name}-orders"
}

# Only this bucket may send to the queue.
resource "aws_sqs_queue_policy" "orders" {
  queue_url = aws_sqs_queue.orders.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "s3.amazonaws.com" }
      Action    = "sqs:SendMessage"
      Resource  = aws_sqs_queue.orders.arn
      Condition = {
        ArnEquals    = { "aws:SourceArn" = aws_s3_bucket.orders.arn }
        StringEquals = { "aws:SourceAccount" = data.aws_caller_identity.me.account_id }
      }
    }]
  })
}

resource "aws_s3_bucket_notification" "orders" {
  bucket = aws_s3_bucket.orders.id
  queue {
    queue_arn     = aws_sqs_queue.orders.arn
    events        = ["s3:ObjectCreated:*"]
    filter_prefix = "orders/"
  }
  depends_on = [aws_sqs_queue_policy.orders]
}

# --- stream, KV and relational database ----------------------------------

resource "aws_msk_cluster" "events" {
  cluster_name           = "${var.name}-events"
  kafka_version          = "3.6.0"
  number_of_broker_nodes = 2

  broker_node_group_info {
    instance_type   = "kafka.t3.small"
    client_subnets  = aws_subnet.private[*].id
    security_groups = [aws_security_group.data.id]
  }

  encryption_info {
    encryption_in_transit {
      client_broker = "TLS_PLAINTEXT"
    }
  }
}

resource "aws_dynamodb_table" "orders" {
  name         = "${var.name}-orders"
  billing_mode = "PAY_PER_REQUEST"
  hash_key     = "id"
  attribute {
    name = "id"
    type = "S"
  }
}

resource "aws_db_subnet_group" "orders" {
  name       = var.name
  subnet_ids = aws_subnet.private[*].id
}

resource "aws_db_instance" "orders" {
  identifier             = "${var.name}-orders"
  engine                 = "postgres"
  instance_class         = "db.t4g.micro"
  allocated_storage      = 20
  db_name                = var.db_name
  username               = var.db_username
  password               = var.db_password
  db_subnet_group_name   = aws_db_subnet_group.orders.name
  vpc_security_group_ids = [aws_security_group.data.id]
  skip_final_snapshot    = true
}

# --- logs ----------------------------------------------------------------

resource "aws_cloudwatch_log_group" "app" {
  for_each          = toset(["service", "worker"])
  name              = "/${var.name}/${each.key}"
  retention_in_days = 7
}

resource "aws_cloudwatch_log_group" "function" {
  name              = "/aws/lambda/${var.name}-consume"
  retention_in_days = 7
}

# --- the function: queue to stream ---------------------------------------

resource "aws_iam_role" "function" {
  name = "${var.name}-function"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "lambda.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}

resource "aws_iam_role_policy" "function" {
  role = aws_iam_role.function.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect   = "Allow"
        Action   = ["sqs:ReceiveMessage", "sqs:DeleteMessage", "sqs:GetQueueAttributes"]
        Resource = aws_sqs_queue.orders.arn
      },
      {
        Effect   = "Allow"
        Action   = "s3:GetObject"
        Resource = "${aws_s3_bucket.orders.arn}/orders/*"
      },
      {
        Effect   = "Allow"
        Action   = ["logs:CreateLogStream", "logs:PutLogEvents"]
        Resource = "${aws_cloudwatch_log_group.function.arn}:*"
      },
    ]
  })
}

data "archive_file" "function" {
  type        = "zip"
  source_dir  = "${path.module}/function"
  output_path = "${path.module}/function.zip"
}

resource "aws_lambda_function" "consume" {
  function_name    = "${var.name}-consume"
  role             = aws_iam_role.function.arn
  runtime          = "python3.12"
  handler          = "handler.handler"
  filename         = data.archive_file.function.output_path
  source_code_hash = data.archive_file.function.output_base64sha256
  timeout          = 30

  environment {
    variables = {
      KAFKA_BOOTSTRAP = aws_msk_cluster.events.bootstrap_brokers
      TOPIC           = "orders"
    }
  }
  depends_on = [aws_cloudwatch_log_group.function, aws_iam_role_policy.function]
}

resource "aws_lambda_event_source_mapping" "consume" {
  event_source_arn = aws_sqs_queue.orders.arn
  function_name    = aws_lambda_function.consume.arn
  batch_size       = 1
}

# --- the service and the worker ------------------------------------------

# In production these roles trust ecs-tasks.amazonaws.com (or your compute).
# Here the account itself may assume them, so the runner can.
resource "aws_iam_role" "app" {
  for_each = toset(["service", "worker"])
  name     = "${var.name}-${each.key}"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { AWS = "arn:aws:iam::${data.aws_caller_identity.me.account_id}:root" }
      Action    = "sts:AssumeRole"
    }]
  })
}

locals {
  # What both processes do: read the config, write logs, publish metrics.
  common_statements = { for k in ["service", "worker"] : k => [
    {
      Effect   = "Allow"
      Action   = "ssm:GetParameter"
      Resource = aws_ssm_parameter.config.arn
    },
    {
      Effect   = "Allow"
      Action   = ["logs:CreateLogStream", "logs:PutLogEvents"]
      Resource = "${aws_cloudwatch_log_group.app[k].arn}:*"
    },
    {
      # PutMetricData has no resource type; the namespace condition scopes it.
      Effect    = "Allow"
      Action    = "cloudwatch:PutMetricData"
      Resource  = "*"
      Condition = { StringEquals = { "cloudwatch:namespace" = var.name } }
    },
  ] }
}

resource "aws_iam_role_policy" "service" {
  role = aws_iam_role.app["service"].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = concat(local.common_statements["service"], [
      {
        Effect   = "Allow"
        Action   = "secretsmanager:GetSecretValue"
        Resource = aws_secretsmanager_secret.api_token.arn
      },
      {
        Effect   = "Allow"
        Action   = "s3:PutObject"
        Resource = "${aws_s3_bucket.orders.arn}/orders/*"
      },
    ])
  })
}

resource "aws_iam_role_policy" "worker" {
  role = aws_iam_role.app["worker"].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = concat(local.common_statements["worker"], [
      {
        Effect   = "Allow"
        Action   = "secretsmanager:GetSecretValue"
        Resource = aws_secretsmanager_secret.db.arn
      },
      {
        Effect   = "Allow"
        Action   = "dynamodb:PutItem"
        Resource = aws_dynamodb_table.orders.arn
      },
    ])
  })
}

# --- what the processes are told -----------------------------------------

output "service" {
  value = {
    role_arn = aws_iam_role.app["service"].arn
    env = {
      AWS_REGION   = var.region
      CONFIG_PARAM = aws_ssm_parameter.config.name
      TOKEN_SECRET = aws_secretsmanager_secret.api_token.name
      BUCKET       = aws_s3_bucket.orders.id
      LOG_GROUP    = aws_cloudwatch_log_group.app["service"].name
    }
  }
}

output "worker" {
  value = {
    role_arn = aws_iam_role.app["worker"].arn
    env = {
      AWS_REGION      = var.region
      CONFIG_PARAM    = aws_ssm_parameter.config.name
      DB_SECRET       = aws_secretsmanager_secret.db.name
      TABLE           = aws_dynamodb_table.orders.name
      KAFKA_BOOTSTRAP = aws_msk_cluster.events.bootstrap_brokers
      TOPIC           = "orders"
      LOG_GROUP       = aws_cloudwatch_log_group.app["worker"].name
    }
  }
}

output "check" {
  value = {
    region       = var.region
    token_secret = aws_secretsmanager_secret.api_token.name
    bucket       = aws_s3_bucket.orders.id
    table        = aws_dynamodb_table.orders.name
    db_secret    = aws_secretsmanager_secret.db.name
    namespace    = var.name
    log_groups   = [for g in aws_cloudwatch_log_group.app : g.name]
  }
}
