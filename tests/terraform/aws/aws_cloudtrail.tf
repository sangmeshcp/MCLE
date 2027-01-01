# verifies(L1): aws/cloudtrail: CreateTrail, StartLogging, DescribeTrails, GetTrailStatus, DeleteTrail

resource "aws_s3_bucket" "logs" {
  bucket        = "mcle-tf-trail"
  force_destroy = true
}

resource "aws_cloudtrail" "this" {
  name                          = "mcle-tf"
  s3_bucket_name                = aws_s3_bucket.logs.id
  include_global_service_events = true
  is_multi_region_trail         = true
  enable_log_file_validation    = true

  event_selector {
    read_write_type           = "WriteOnly"
    include_management_events = true
  }

  insight_selector {
    insight_type = "ApiCallRateInsight"
  }

  tags = { env = "test" }
}
