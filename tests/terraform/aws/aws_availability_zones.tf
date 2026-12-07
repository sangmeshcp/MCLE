# verifies(L1): aws/ec2: DescribeAvailabilityZones

data "aws_availability_zones" "available" {
  state = "available"
}

data "aws_availability_zones" "no_local_zones" {
  all_availability_zones = true
  filter {
    name   = "opt-in-status"
    values = ["opt-in-not-required"]
  }
}

resource "aws_vpc" "v" {
  cidr_block = "10.31.0.0/16"
}

resource "aws_subnet" "per_az" {
  count             = 2
  vpc_id            = aws_vpc.v.id
  cidr_block        = cidrsubnet(aws_vpc.v.cidr_block, 8, count.index)
  availability_zone = data.aws_availability_zones.available.names[count.index]
}

output "zones" {
  value = data.aws_availability_zones.no_local_zones.zone_ids
}
