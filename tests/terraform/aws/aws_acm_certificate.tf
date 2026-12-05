# verifies(L1): aws/acm: RequestCertificate, DescribeCertificate, ListTagsForCertificate, DeleteCertificate

resource "aws_acm_certificate" "this" {
  domain_name               = "app.example.com"
  subject_alternative_names = ["www.app.example.com"]
  validation_method         = "DNS"
  tags                      = { env = "test" }

  lifecycle {
    create_before_destroy = true
  }
}

resource "aws_acm_certificate_validation" "this" {
  certificate_arn         = aws_acm_certificate.this.arn
  validation_record_fqdns = [for o in aws_acm_certificate.this.domain_validation_options : o.resource_record_name]
}
