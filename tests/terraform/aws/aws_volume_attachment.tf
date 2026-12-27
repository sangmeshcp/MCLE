# verifies(L1): aws/ec2: AttachVolume, DetachVolume, CreateVolume, DeleteVolume, RunInstances

resource "aws_instance" "host" {
  ami               = "ami-12345678"
  instance_type     = "t3.micro"
  availability_zone = "us-east-1a"
}

resource "aws_ebs_volume" "data" {
  availability_zone = "us-east-1a"
  size              = 1
}

resource "aws_volume_attachment" "this" {
  device_name = "/dev/sdf"
  volume_id   = aws_ebs_volume.data.id
  instance_id = aws_instance.host.id
}
