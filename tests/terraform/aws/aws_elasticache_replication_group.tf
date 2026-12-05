# verifies(L1): aws/elasticache: CreateReplicationGroup, DescribeReplicationGroups, DescribeCacheClusters, DeleteReplicationGroup, CreateCacheSubnetGroup, DescribeCacheSubnetGroups, DeleteCacheSubnetGroup, CreateCacheParameterGroup, DescribeCacheParameterGroups, ModifyCacheParameterGroup, DescribeCacheParameters, DeleteCacheParameterGroup, ListTagsForResource

resource "aws_vpc" "this" {
  cidr_block = "10.42.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.this.id
  cidr_block        = "10.42.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_subnet" "b" {
  vpc_id            = aws_vpc.this.id
  cidr_block        = "10.42.2.0/24"
  availability_zone = "us-east-1b"
}

resource "aws_security_group" "redis" {
  name   = "mcle-redis"
  vpc_id = aws_vpc.this.id
}

resource "aws_elasticache_subnet_group" "this" {
  name       = "mcle-cache"
  subnet_ids = [aws_subnet.a.id, aws_subnet.b.id]
  tags       = { env = "test" }
}

resource "aws_elasticache_parameter_group" "this" {
  name   = "mcle-redis7"
  family = "redis7"

  parameter {
    name  = "maxmemory-policy"
    value = "allkeys-lru"
  }
}

resource "aws_elasticache_replication_group" "this" {
  replication_group_id       = "mcle-redis"
  description                = "app cache"
  engine                     = "redis"
  engine_version             = "7.1"
  node_type                  = "cache.t3.micro"
  num_cache_clusters         = 2
  port                       = 6379
  parameter_group_name       = aws_elasticache_parameter_group.this.name
  subnet_group_name          = aws_elasticache_subnet_group.this.name
  security_group_ids         = [aws_security_group.redis.id]
  automatic_failover_enabled = true
  multi_az_enabled           = true
  at_rest_encryption_enabled = true
  transit_encryption_enabled = true
  snapshot_retention_limit   = 3
  snapshot_window            = "02:00-03:00"
  maintenance_window         = "sun:05:00-sun:06:00"
  apply_immediately          = true
  tags                       = { env = "test" }
}

output "primary_endpoint" {
  value = aws_elasticache_replication_group.this.primary_endpoint_address
}
