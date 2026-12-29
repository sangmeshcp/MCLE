# verifies(L1): aws/apprunner: CreateVpcConnector, DescribeVpcConnector, DeleteVpcConnector, CreateConnection, ListConnections, DeleteConnection

resource "aws_apprunner_vpc_connector" "this" {
  vpc_connector_name = "mcle-tf-connector"
  subnets            = ["subnet-0123456789abcdef0"]
  security_groups    = ["sg-0123456789abcdef0"]
}

resource "aws_apprunner_connection" "this" {
  connection_name = "mcle-tf-connection"
  provider_type   = "GITHUB"
}
