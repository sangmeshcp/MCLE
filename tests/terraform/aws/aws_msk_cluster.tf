# verifies(L1): aws/kafka: CreateCluster, DescribeCluster, DeleteCluster, GetBootstrapBrokers

resource "aws_msk_cluster" "this" {
  cluster_name           = "mcle-tf-msk"
  kafka_version          = "3.6.0"
  number_of_broker_nodes = 2

  broker_node_group_info {
    instance_type   = "kafka.t3.small"
    client_subnets  = ["subnet-0a1b2c3d", "subnet-4e5f6a7b"]
    security_groups = ["sg-0a1b2c3d"]
  }

  tags = {
    env = "test"
  }
}
