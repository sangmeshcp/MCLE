# verifies(L1): aws/ecs: CreateCluster, DeleteCluster, DescribeClusters

resource "aws_ecs_cluster" "this" {
  name = "mcle-tf-cluster"
  setting {
    name  = "containerInsights"
    value = "enabled"
  }
  tags = { env = "test" }
}
