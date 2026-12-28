# verifies(L1): aws/kafka: CreateConfiguration, DescribeConfiguration, DescribeConfigurationRevision, DeleteConfiguration

resource "aws_msk_configuration" "this" {
  name              = "mcle-tf"
  server_properties = "auto.create.topics.enable = true"
}
