# verifies(L1): aws/mq: CreateBroker, DescribeBroker, DeleteBroker, DescribeUser

resource "aws_mq_broker" "this" {
  broker_name        = "mcle-tf-broker"
  engine_type        = "ActiveMQ"
  engine_version     = "5.19"
  host_instance_type = "mq.t3.micro"

  user {
    username       = "admin"
    password       = "terraform-password-1"
    console_access = true
    groups         = ["admins"]
  }

  logs {
    general = true
    audit   = false
  }

  tags = { env = "test" }
}

resource "aws_mq_broker" "rabbit" {
  broker_name                = "mcle-tf-rabbit"
  engine_type                = "RabbitMQ"
  engine_version             = "4.2"
  host_instance_type         = "mq.m7g.medium"
  auto_minor_version_upgrade = true

  user {
    username = "admin"
    password = "terraform-password-1"
  }
}
