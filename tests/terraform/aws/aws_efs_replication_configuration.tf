# verifies(L1): aws/efs: CreateReplicationConfiguration, DescribeReplicationConfigurations
# verifies(L1): aws/efs: DeleteReplicationConfiguration

resource "aws_efs_file_system" "this" {
  creation_token = "mcle-tf-source"
}

resource "aws_efs_replication_configuration" "this" {
  source_file_system_id = aws_efs_file_system.this.id

  destination {
    region = "us-west-2"
  }
}
