# verifies(L1): aws/ec2: CreateTransitGateway, DescribeTransitGateways, DeleteTransitGateway, CreateTransitGatewayVpcAttachment, DescribeTransitGatewayVpcAttachments, DeleteTransitGatewayVpcAttachment

resource "aws_vpc" "v" {
  cidr_block = "10.36.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.36.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_ec2_transit_gateway" "this" {
  description                     = "mcle-tf-tgw"
  amazon_side_asn                 = 64512
  default_route_table_association = "enable"
  default_route_table_propagation = "enable"
  tags                            = { Name = "mcle-tf-tgw" }
}

resource "aws_ec2_transit_gateway_vpc_attachment" "this" {
  transit_gateway_id = aws_ec2_transit_gateway.this.id
  vpc_id             = aws_vpc.v.id
  subnet_ids         = [aws_subnet.a.id]
  dns_support        = "enable"
  tags               = { Name = "mcle-tf-tgw-attach" }
}
