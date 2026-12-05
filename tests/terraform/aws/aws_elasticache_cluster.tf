# verifies(L1): aws/elasticache: CreateCacheCluster, DeleteCacheCluster

resource "aws_elasticache_cluster" "this" {
  cluster_id      = "mcle-memcached"
  engine          = "memcached"
  node_type       = "cache.t3.micro"
  num_cache_nodes = 2
  port            = 11211
  az_mode         = "cross-az"

  preferred_availability_zones = ["us-east-1a", "us-east-1b"]

  tags = { env = "test" }
}

output "configuration_endpoint" {
  value = aws_elasticache_cluster.this.configuration_endpoint
}
