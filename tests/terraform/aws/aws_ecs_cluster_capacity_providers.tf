# verifies(L1): aws/ecs: PutClusterCapacityProviders

resource "aws_ecs_cluster" "this" {
  name = "mcle-tf-providers"
}

resource "aws_ecs_cluster_capacity_providers" "this" {
  cluster_name       = aws_ecs_cluster.this.name
  capacity_providers = ["FARGATE", "FARGATE_SPOT"]
  default_capacity_provider_strategy {
    capacity_provider = "FARGATE"
    weight            = 1
    base              = 1
  }
}
