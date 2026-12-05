# verifies(L1): aws/cloudfront: CreateOriginAccessControl, GetOriginAccessControl, DeleteOriginAccessControl

resource "aws_cloudfront_origin_access_control" "this" {
  name                              = "mcle-oac"
  description                       = "S3 origin access"
  origin_access_control_origin_type = "s3"
  signing_behavior                  = "always"
  signing_protocol                  = "sigv4"
}
