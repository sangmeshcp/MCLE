# verifies(L1): aws/config: PutConfigurationAggregator, DescribeConfigurationAggregators, DeleteConfigurationAggregator
# verifies(L1): aws/config: PutAggregationAuthorization, DescribeAggregationAuthorizations, DeleteAggregationAuthorization
# verifies(L1): aws/config: PutRetentionConfiguration, DescribeRetentionConfigurations, DeleteRetentionConfiguration

resource "aws_config_configuration_aggregator" "this" {
  name = "mcle-tf"

  account_aggregation_source {
    account_ids = ["000000000000"]
    regions     = ["us-east-1"]
  }

  tags = { env = "test" }
}

resource "aws_config_aggregate_authorization" "this" {
  account_id            = "111122223333"
  authorized_aws_region = "eu-west-1"
}

resource "aws_config_retention_configuration" "this" {
  retention_period_in_days = 90
}
