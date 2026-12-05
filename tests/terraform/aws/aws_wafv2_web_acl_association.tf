# verifies(L1): aws/wafv2: AssociateWebACL, GetWebACLForResource, DisassociateWebACL

resource "aws_vpc" "v" {
  cidr_block = "10.31.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.31.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_subnet" "b" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.31.2.0/24"
  availability_zone = "us-east-1b"
}

resource "aws_lb" "this" {
  name               = "mcle-waf-lb"
  internal           = true
  load_balancer_type = "application"
  subnets            = [aws_subnet.a.id, aws_subnet.b.id]
}

resource "aws_wafv2_web_acl" "this" {
  name  = "mcle-assoc-acl"
  scope = "REGIONAL"

  default_action {
    allow {}
  }

  visibility_config {
    cloudwatch_metrics_enabled = false
    metric_name                = "mcle-assoc-acl"
    sampled_requests_enabled   = false
  }
}

resource "aws_wafv2_web_acl_association" "this" {
  resource_arn = aws_lb.this.arn
  web_acl_arn  = aws_wafv2_web_acl.this.arn
}
