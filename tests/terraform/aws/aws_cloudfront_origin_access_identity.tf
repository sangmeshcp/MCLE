# verifies(L1): aws/cloudfront: CreateCloudFrontOriginAccessIdentity, GetCloudFrontOriginAccessIdentity, DeleteCloudFrontOriginAccessIdentity

resource "aws_cloudfront_origin_access_identity" "this" {
  comment = "mcle static site"
}
