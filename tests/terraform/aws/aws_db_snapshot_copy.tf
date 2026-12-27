# verifies(L1): aws/rds: CopyDBSnapshot, RestoreDBInstanceFromDBSnapshot, DescribeOrderableDBInstanceOptions

data "aws_rds_orderable_db_instance" "this" {
  engine                     = "postgres"
  engine_version             = "16.4"
  preferred_instance_classes = ["db.t3.micro"]
}

resource "aws_db_instance" "source" {
  identifier          = "mcle-tf-copy-source"
  engine              = data.aws_rds_orderable_db_instance.this.engine
  engine_version      = data.aws_rds_orderable_db_instance.this.engine_version
  instance_class      = data.aws_rds_orderable_db_instance.this.instance_class
  allocated_storage   = 20
  username            = "app"
  password            = "password123"
  skip_final_snapshot = true
}

resource "aws_db_snapshot" "this" {
  db_instance_identifier = aws_db_instance.source.identifier
  db_snapshot_identifier = "mcle-tf-snapshot"
}

resource "aws_db_snapshot_copy" "this" {
  source_db_snapshot_identifier = aws_db_snapshot.this.db_snapshot_arn
  target_db_snapshot_identifier = "mcle-tf-snapshot-copy"
}

resource "aws_db_instance" "restored" {
  identifier          = "mcle-tf-restored"
  instance_class      = "db.t3.micro"
  snapshot_identifier = aws_db_snapshot_copy.this.target_db_snapshot_identifier
  skip_final_snapshot = true
}
