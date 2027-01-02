# verifies(L1): aws/dms: CreateReplicationInstance, DescribeReplicationInstances, DeleteReplicationInstance
resource "aws_dms_replication_instance" "test" {
  replication_instance_id    = "tf-mover"
  replication_instance_class = "dms.t3.micro"
  allocated_storage          = 20

  tags = {
    team = "a"
  }
}
