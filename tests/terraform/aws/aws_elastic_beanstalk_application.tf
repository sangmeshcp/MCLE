# verifies(L1): aws/elasticbeanstalk: CreateApplication, DescribeApplications, DeleteApplication
resource "aws_elastic_beanstalk_application" "test" {
  name        = "tf-shop"
  description = "records only"

  tags = {
    team = "a"
  }
}
