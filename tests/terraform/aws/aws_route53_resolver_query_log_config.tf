# verifies(L1): aws/route53resolver: CreateResolverQueryLogConfig, GetResolverQueryLogConfig
# verifies(L1): aws/route53resolver: AssociateResolverQueryLogConfig, DisassociateResolverQueryLogConfig

resource "aws_vpc" "this" {
  cidr_block = "10.0.0.0/16"
}

resource "aws_s3_bucket" "logs" {
  bucket        = "mcle-tf-query-logs"
  force_destroy = true
}

resource "aws_route53_resolver_query_log_config" "this" {
  name            = "mcle-tf"
  destination_arn = aws_s3_bucket.logs.arn
}

resource "aws_route53_resolver_query_log_config_association" "this" {
  resolver_query_log_config_id = aws_route53_resolver_query_log_config.this.id
  resource_id                  = aws_vpc.this.id
}
