# verifies(L2): aws/codeartifact: CreateDomain, DescribeDomain, DeleteDomain, ListTagsForResource, PutDomainPermissionsPolicy, GetDomainPermissionsPolicy, DeleteDomainPermissionsPolicy

resource "aws_codeartifact_domain" "this" {
  domain = "mcle-tf-domain"
  tags   = { env = "test" }
}

resource "aws_codeartifact_domain_permissions_policy" "this" {
  domain = aws_codeartifact_domain.this.domain
  policy_document = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { AWS = "*" }, Action = "codeartifact:DescribeDomain", Resource = "*" }]
  })
}
