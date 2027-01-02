# verifies(L1): aws/elasticbeanstalk: CreateEnvironment, DescribeEnvironments, TerminateEnvironment
resource "aws_elastic_beanstalk_application" "test" {
  name = "tf-env"
}

resource "aws_elastic_beanstalk_environment" "test" {
  name                = "tf-env-test"
  application         = aws_elastic_beanstalk_application.test.name
  solution_stack_name = "64bit Amazon Linux 2023 v4.0.0 running Python 3.11"

  setting {
    namespace = "aws:elasticbeanstalk:application:environment"
    name      = "STAGE"
    value     = "test"
  }
}
