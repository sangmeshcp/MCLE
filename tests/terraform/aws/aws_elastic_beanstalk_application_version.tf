# verifies(L1): aws/elasticbeanstalk: CreateApplicationVersion, DescribeApplicationVersions
resource "aws_elastic_beanstalk_application" "test" {
  name = "tf-versioned"
}

resource "aws_elastic_beanstalk_application_version" "test" {
  application = aws_elastic_beanstalk_application.test.name
  name        = "v1"
  bucket      = "tf-bundles"
  key         = "app.zip"
}
