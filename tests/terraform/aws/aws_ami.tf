# verifies(L1): aws/ec2: RegisterImage, DescribeImages, DeregisterImage, CreateSnapshot

resource "aws_ebs_volume" "v" {
  availability_zone = "us-east-1a"
  size              = 8
}

resource "aws_ebs_snapshot" "s" {
  volume_id = aws_ebs_volume.v.id
}

resource "aws_ami" "this" {
  name                = "mcle-tf-registered"
  virtualization_type = "hvm"
  root_device_name    = "/dev/xvda"

  ebs_block_device {
    device_name = "/dev/xvda"
    snapshot_id = aws_ebs_snapshot.s.id
  }
}
