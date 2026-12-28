# verifies(L1): aws/autoscaling: CreateLaunchConfiguration, DescribeLaunchConfigurations, DeleteLaunchConfiguration

data "aws_ami" "al" {
  most_recent = true
  owners      = ["amazon"]

  filter {
    name   = "name"
    values = ["al2023-ami-2023.*-x86_64"]
  }
  filter {
    name   = "virtualization-type"
    values = ["hvm"]
  }
}

resource "aws_launch_configuration" "this" {
  name          = "mcle-tf-lc"
  image_id      = data.aws_ami.al.id
  instance_type = "t3.micro"

  root_block_device {
    volume_size = 20
  }
}
