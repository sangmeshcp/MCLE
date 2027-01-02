# verifies(L1): aws/dsql: CreateCluster, GetCluster, DeleteCluster
resource "aws_dsql_cluster" "test" {
  deletion_protection_enabled = false

  tags = {
    team = "a"
  }
}
