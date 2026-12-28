# verifies(L1): aws/ec2: DescribeInstanceTypeOfferings, DescribeRegions

data "aws_ec2_instance_type_offerings" "o" {
  location_type = "availability-zone"

  filter {
    name   = "instance-type"
    values = ["t3.micro"]
  }
}

data "aws_regions" "all" {}

data "aws_ssm_parameter" "al" {
  name = "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-x86_64"
}

data "aws_ec2_managed_prefix_list" "cf" {
  name = "com.amazonaws.global.cloudfront.origin-facing"
}

output "zones" {
  value = data.aws_ec2_instance_type_offerings.o.locations
}
