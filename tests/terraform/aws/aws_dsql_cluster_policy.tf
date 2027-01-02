# verifies(L1): aws/dsql: PutClusterPolicy, GetClusterPolicy, DeleteClusterPolicy
# needs: hashicorp/aws >= 6.61.0
data "aws_caller_identity" "current" {}

resource "aws_dsql_cluster" "test" {
  deletion_protection_enabled = false
}

resource "aws_dsql_cluster_policy" "test" {
  identifier = aws_dsql_cluster.test.identifier
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { AWS = "arn:aws:iam::${data.aws_caller_identity.current.account_id}:root" }
      Action    = "dsql:DbConnect"
      Resource  = "*"
    }]
  })
}
