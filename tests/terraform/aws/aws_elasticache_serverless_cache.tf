# verifies(L1): aws/elasticache: CreateServerlessCache, DescribeServerlessCaches, DeleteServerlessCache

resource "aws_vpc" "this" {
  cidr_block = "10.43.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.this.id
  cidr_block        = "10.43.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_subnet" "b" {
  vpc_id            = aws_vpc.this.id
  cidr_block        = "10.43.2.0/24"
  availability_zone = "us-east-1b"
}

resource "aws_elasticache_serverless_cache" "this" {
  name                 = "mcle-serverless"
  engine               = "valkey"
  major_engine_version = "8"
  description          = "serverless cache"
  subnet_ids           = [aws_subnet.a.id, aws_subnet.b.id]

  cache_usage_limits {
    data_storage {
      maximum = 10
      unit    = "GB"
    }
    ecpu_per_second {
      maximum = 5000
    }
  }

  tags = { env = "test" }
}

output "endpoint" {
  value = aws_elasticache_serverless_cache.this.endpoint
}
