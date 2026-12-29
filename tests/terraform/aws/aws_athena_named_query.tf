# verifies(L1): aws/athena: CreateWorkGroup, GetWorkGroup, DeleteWorkGroup, CreateNamedQuery, GetNamedQuery, DeleteNamedQuery, ListTagsForResource, CreateDataCatalog, GetDataCatalog, DeleteDataCatalog, CreatePreparedStatement, GetPreparedStatement, DeletePreparedStatement

resource "aws_athena_workgroup" "this" {
  name = "mcle-tf-workgroup"

  configuration {
    result_configuration {
      output_location = "s3://mcle-tf/results/"
    }
  }

  tags = { env = "test" }
}

resource "aws_athena_named_query" "this" {
  name      = "mcle-tf-query"
  workgroup = aws_athena_workgroup.this.id
  database  = "default"
  query     = "SELECT 1"
}

resource "aws_athena_prepared_statement" "this" {
  name            = "mcle_tf_statement"
  workgroup       = aws_athena_workgroup.this.name
  query_statement = "SELECT ?"
}

resource "aws_athena_data_catalog" "this" {
  name        = "mcle-tf-catalog"
  description = "hive"
  type        = "HIVE"

  parameters = {
    "metadata-function" = "arn:aws:lambda:us-east-1:000000000000:function:hive"
  }
}
