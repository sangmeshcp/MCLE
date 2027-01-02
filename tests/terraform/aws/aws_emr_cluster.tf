# verifies(L1): aws/emr: RunJobFlow, DescribeCluster, ListInstanceGroups, ListBootstrapActions, TerminateJobFlows
resource "aws_emr_cluster" "test" {
  name                              = "tf-emr"
  release_label                     = "emr-7.5.0"
  applications                      = ["Spark"]
  service_role                      = aws_iam_role.service.arn
  keep_job_flow_alive_when_no_steps = true
  termination_protection            = false

  ec2_attributes {
    instance_profile = "tf-emr-profile"
  }

  master_instance_group {
    instance_type = "m5.xlarge"
  }

  core_instance_group {
    instance_type  = "m5.xlarge"
    instance_count = 2
  }

  tags = {
    team = "data"
  }
}

resource "aws_iam_role" "service" {
  name = "tf-emr-service"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "elasticmapreduce.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}
