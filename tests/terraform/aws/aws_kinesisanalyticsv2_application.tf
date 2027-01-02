resource "aws_iam_role" "flink" {
  name = "tf-flink"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole",
    Principal = { Service = "kinesisanalytics.amazonaws.com" } }]
  })
}

resource "aws_s3_bucket" "code" {
  bucket = "tf-flink-code"
}

resource "aws_s3_object" "jar" {
  bucket  = aws_s3_bucket.code.bucket
  key     = "app.jar"
  content = "PK-jar"
}

resource "aws_kinesisanalyticsv2_application" "app" {
  name                   = "tf-flink"
  runtime_environment    = "FLINK-1_20"
  service_execution_role = aws_iam_role.flink.arn

  application_configuration {
    application_code_configuration {
      code_content_type = "ZIPFILE"
      code_content {
        s3_content_location {
          bucket_arn = aws_s3_bucket.code.arn
          file_key   = aws_s3_object.jar.key
        }
      }
    }
    environment_properties {
      property_group {
        property_group_id = "g"
        property_map      = { k = "v" }
      }
    }
    flink_application_configuration {
      parallelism_configuration {
        configuration_type = "CUSTOM"
        parallelism        = 2
      }
    }
    application_snapshot_configuration {
      snapshots_enabled = false
    }
  }

  tags = { env = "test" }
}
