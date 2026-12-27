# verifies(L1): aws/ec2: CreateVolume, DescribeVolumes, DeleteVolume

resource "aws_ebs_volume" "this" {
  availability_zone = "us-east-1a"
  size              = 10
  type              = "gp3"
  tags              = { Name = "mcle-tf-volume" }
}
