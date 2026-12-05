# verifies(L1): aws/cloudfront: CreateResponseHeadersPolicy, GetResponseHeadersPolicy, DeleteResponseHeadersPolicy

resource "aws_cloudfront_response_headers_policy" "this" {
  name    = "mcle-headers"
  comment = "Security and CORS headers"

  cors_config {
    access_control_allow_credentials = false
    origin_override                  = true

    access_control_allow_headers {
      items = ["*"]
    }
    access_control_allow_methods {
      items = ["GET", "HEAD", "OPTIONS"]
    }
    access_control_allow_origins {
      items = ["https://app.example.com"]
    }
  }

  security_headers_config {
    content_type_options {
      override = true
    }
    frame_options {
      frame_option = "DENY"
      override     = true
    }
    strict_transport_security {
      access_control_max_age_sec = 63072000
      include_subdomains         = true
      preload                    = true
      override                   = true
    }
  }

  custom_headers_config {
    items {
      header   = "X-Served-By"
      value    = "edge"
      override = true
    }
  }
}
