# verifies(L1): aws/ec2: CreateFlowLogs, DescribeFlowLogs, DeleteFlowLogs

resource "aws_vpc" "v" {
  cidr_block = "10.40.0.0/16"
}

resource "aws_subnet" "s" {
  vpc_id     = aws_vpc.v.id
  cidr_block = "10.40.1.0/24"
}

resource "aws_cloudwatch_log_group" "g" {
  name = "mcle-tf-flow"
}

resource "aws_iam_role" "r" {
  name = "mcle-tf-flow"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "vpc-flow-logs.amazonaws.com" } }]
  })
}

resource "aws_flow_log" "this" {
  vpc_id          = aws_vpc.v.id
  traffic_type    = "ALL"
  log_destination = aws_cloudwatch_log_group.g.arn
  iam_role_arn    = aws_iam_role.r.arn
}
