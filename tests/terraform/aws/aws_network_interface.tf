# verifies(L1): aws/ec2: CreateNetworkInterface, AttachNetworkInterface, DescribeNetworkInterfaces, DetachNetworkInterface, DeleteNetworkInterface

resource "aws_vpc" "v" {
  cidr_block = "10.40.0.0/16"
}

resource "aws_subnet" "s" {
  vpc_id     = aws_vpc.v.id
  cidr_block = "10.40.1.0/24"
}

resource "aws_network_interface" "this" {
  subnet_id   = aws_subnet.s.id
  private_ips = ["10.40.1.50"]
  description = "mcle-tf"
}

resource "aws_instance" "i" {
  ami           = "ami-0abcdef1234567890"
  instance_type = "t3.micro"
  subnet_id     = aws_subnet.s.id
}

resource "aws_network_interface_attachment" "a" {
  instance_id          = aws_instance.i.id
  network_interface_id = aws_network_interface.this.id
  device_index         = 1
}

resource "aws_eip" "e" {
  network_interface = aws_network_interface.this.id
  depends_on        = [aws_network_interface_attachment.a]
}
