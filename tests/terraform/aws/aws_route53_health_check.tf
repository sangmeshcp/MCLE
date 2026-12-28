# verifies(L1): aws/route53: CreateHealthCheck, GetHealthCheck, DeleteHealthCheck, CreateReusableDelegationSet, DeleteReusableDelegationSet, CreateQueryLoggingConfig, DeleteQueryLoggingConfig

resource "aws_route53_health_check" "this" {
  fqdn              = "example.com"
  port              = 80
  type              = "HTTP"
  resource_path     = "/"
  failure_threshold = 3
  request_interval  = 30
  tags              = { env = "test" }
}

resource "aws_route53_delegation_set" "this" {
  reference_name = "mcle-tf"
}

resource "aws_route53_zone" "public" {
  name              = "mcle-tf-hc.example.com"
  delegation_set_id = aws_route53_delegation_set.this.id
}

resource "aws_route53_query_log" "this" {
  zone_id                  = aws_route53_zone.public.zone_id
  cloudwatch_log_group_arn = "arn:aws:logs:us-east-1:000000000000:log-group:/aws/route53/mcle-tf"
}
