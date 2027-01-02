# verifies(L1): aws/mq: CreateConfiguration, UpdateConfiguration, DescribeConfiguration, DescribeConfigurationRevision

resource "aws_mq_configuration" "this" {
  name           = "mcle-tf-config"
  engine_type    = "ActiveMQ"
  engine_version = "5.19"

  data = <<DATA
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<broker xmlns="http://activemq.apache.org/schema/core">
</broker>
DATA

  tags = { env = "test" }
}
