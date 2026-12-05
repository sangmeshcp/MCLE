# verifies(L1): aws/cloudfront: CreateOriginRequestPolicy, GetOriginRequestPolicy, DeleteOriginRequestPolicy

data "aws_cloudfront_origin_request_policy" "all_viewer" {
  name = "Managed-AllViewer"
}

resource "aws_cloudfront_origin_request_policy" "this" {
  name    = "mcle-origin-request"
  comment = "Forward selected values"

  cookies_config {
    cookie_behavior = "whitelist"
    cookies {
      items = ["session"]
    }
  }
  headers_config {
    header_behavior = "whitelist"
    headers {
      items = ["Origin", "CloudFront-Viewer-Country"]
    }
  }
  query_strings_config {
    query_string_behavior = "all"
  }
}
