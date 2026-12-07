# verifies(L1): aws/elasticache: CreateCacheParameterGroup, DescribeCacheParameterGroups, ModifyCacheParameterGroup, DeleteCacheParameterGroup

resource "aws_elasticache_parameter_group" "this" {
  name   = "mcle-tf-redis7"
  family = "redis7"

  parameter {
    name  = "maxmemory-policy"
    value = "allkeys-lru"
  }

  parameter {
    name  = "notify-keyspace-events"
    value = "Ex"
  }

  tags = { env = "test" }
}
