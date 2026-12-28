# verifies(L1): aws/ec2: CreateImage, DescribeImages, DeregisterImage, DeleteSnapshot, RunInstances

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

data "aws_ami" "ubuntu" {
  most_recent = true
  owners      = ["099720109477"]

  filter {
    name   = "name"
    values = ["ubuntu/images/hvm-ssd*/ubuntu-jammy-22.04-amd64-server-*"]
  }
}

resource "aws_instance" "i" {
  ami           = data.aws_ami.ubuntu.id
  instance_type = "t3.micro"
  user_data     = "#!/bin/sh"

  root_block_device {
    volume_size = 12
  }
}

resource "aws_ami_from_instance" "this" {
  name               = "mcle-tf-golden"
  source_instance_id = aws_instance.i.id
  tags               = { Name = "golden" }
}

resource "aws_instance" "from" {
  ami           = aws_ami_from_instance.this.id
  instance_type = "t3.micro"
}

resource "aws_instance" "al" {
  ami           = data.aws_ami.al.id
  instance_type = "t3.micro"
}
