# verifies(L1): aws/lakeformation: RegisterResource, DescribeResource, DeregisterResource
resource "aws_s3_bucket" "test" {
  bucket = "tf-lakeformation-resource"
}

resource "aws_lakeformation_resource" "test" {
  arn                     = aws_s3_bucket.test.arn
  use_service_linked_role = true
}
