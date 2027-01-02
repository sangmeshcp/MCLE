# verifies(L1): aws/efs: CreateMountTarget, DescribeMountTargets, DescribeMountTargetSecurityGroups
# verifies(L1): aws/efs: DeleteMountTarget, CreateAccessPoint, DescribeAccessPoints, DeleteAccessPoint

resource "aws_vpc" "this" {
  cidr_block = "10.0.0.0/16"
}

resource "aws_subnet" "this" {
  vpc_id     = aws_vpc.this.id
  cidr_block = "10.0.1.0/24"
}

resource "aws_security_group" "this" {
  name   = "mcle-tf-efs"
  vpc_id = aws_vpc.this.id
}

resource "aws_efs_file_system" "this" {
  creation_token = "mcle-tf-mount"
}

resource "aws_efs_mount_target" "this" {
  file_system_id  = aws_efs_file_system.this.id
  subnet_id       = aws_subnet.this.id
  security_groups = [aws_security_group.this.id]
}

resource "aws_efs_access_point" "this" {
  file_system_id = aws_efs_file_system.this.id

  posix_user {
    uid = 1000
    gid = 1000
  }

  root_directory {
    path = "/app"
    creation_info {
      owner_uid   = 1000
      owner_gid   = 1000
      permissions = "755"
    }
  }
}
