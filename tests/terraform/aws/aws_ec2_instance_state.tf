# verifies(L1): aws/ec2: StopInstances, DescribeInstances, DescribeInstanceStatus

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

resource "aws_instance" "i" {
  ami                     = data.aws_ami.al.id
  instance_type           = "t3.micro"
  disable_api_termination = false
}

resource "aws_ec2_instance_state" "this" {
  instance_id = aws_instance.i.id
  state       = "stopped"
}
