# verifies(L1): aws/ec2: CreateLaunchTemplate, DescribeLaunchTemplates, DescribeLaunchTemplateVersions, DeleteLaunchTemplate

resource "aws_vpc" "this" {
  cidr_block = "10.40.0.0/16"
}

resource "aws_subnet" "this" {
  vpc_id     = aws_vpc.this.id
  cidr_block = "10.40.1.0/24"
}

resource "aws_security_group" "this" {
  name   = "mcle-lt"
  vpc_id = aws_vpc.this.id
}

resource "aws_launch_template" "this" {
  name                   = "mcle-app"
  description            = "app servers"
  image_id               = "ami-0123456789abcdef0"
  instance_type          = "t3.micro"
  update_default_version = true
  user_data              = base64encode("#!/bin/sh\necho hello\n")

  block_device_mappings {
    device_name = "/dev/xvda"
    ebs {
      volume_size           = 20
      volume_type           = "gp3"
      encrypted             = true
      delete_on_termination = true
    }
  }

  network_interfaces {
    associate_public_ip_address = false
    subnet_id                   = aws_subnet.this.id
    security_groups             = [aws_security_group.this.id]
  }

  iam_instance_profile {
    name = "app-profile"
  }

  metadata_options {
    http_endpoint               = "enabled"
    http_tokens                 = "required"
    http_put_response_hop_limit = 2
  }

  monitoring {
    enabled = true
  }

  tag_specifications {
    resource_type = "instance"
    tags          = { Name = "app" }
  }

  tags = { env = "test" }
}

output "latest_version" {
  value = aws_launch_template.this.latest_version
}
