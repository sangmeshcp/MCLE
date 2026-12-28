# verifies(L1): aws/ec2: CopyImage, DescribeImages, DeregisterImage, ModifyImageAttribute, DescribeImageAttribute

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

resource "aws_ami_copy" "this" {
  name              = "mcle-tf-copy"
  source_ami_id     = data.aws_ami.al.id
  source_ami_region = "us-east-1"
}

resource "aws_ami_launch_permission" "p" {
  image_id   = aws_ami_copy.this.id
  account_id = "111111111111"
}
