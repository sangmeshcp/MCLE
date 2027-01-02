# verifies(L2): aws/codeartifact: CreateRepository, DescribeRepository, DeleteRepository, AssociateExternalConnection, PutRepositoryPermissionsPolicy, GetRepositoryPermissionsPolicy, DeleteRepositoryPermissionsPolicy

resource "aws_codeartifact_domain" "this" {
  domain = "mcle-tf-repos"
}

resource "aws_codeartifact_repository" "upstream" {
  domain     = aws_codeartifact_domain.this.domain
  repository = "public"
  external_connections {
    external_connection_name = "public:npmjs"
  }
}

resource "aws_codeartifact_repository" "this" {
  domain     = aws_codeartifact_domain.this.domain
  repository = "app"
  upstream {
    repository_name = aws_codeartifact_repository.upstream.repository
  }
}

resource "aws_codeartifact_repository_permissions_policy" "this" {
  domain     = aws_codeartifact_domain.this.domain
  repository = aws_codeartifact_repository.this.repository
  policy_document = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { AWS = "*" }, Action = "codeartifact:DescribeRepository", Resource = "*" }]
  })
}
