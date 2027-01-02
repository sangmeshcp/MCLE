# verifies(L1): aws/elasticbeanstalk: CreateConfigurationTemplate, DescribeConfigurationSettings
resource "aws_elastic_beanstalk_application" "test" {
  name = "tf-templated"
}

resource "aws_elastic_beanstalk_configuration_template" "test" {
  name                = "base"
  application         = aws_elastic_beanstalk_application.test.name
  solution_stack_name = "64bit Amazon Linux 2023 v4.0.0 running Python 3.11"
}
