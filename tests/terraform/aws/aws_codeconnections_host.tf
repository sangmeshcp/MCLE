# verifies(L2): aws/codeconnections: CreateHost, GetHost, DeleteHost

resource "aws_codeconnections_host" "this" {
  name              = "mcle-tf-host"
  provider_endpoint = "https://git.example.com"
  provider_type     = "GitHubEnterpriseServer"
}
