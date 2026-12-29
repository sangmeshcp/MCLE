# verifies(L1): aws/glue: CreateDatabase, GetDatabase, DeleteDatabase, CreateTable, GetTable, DeleteTable, GetTags, CreateConnection, GetConnection, DeleteConnection

# The run skips the provider's account lookup, so the catalog id is named here.
data "aws_caller_identity" "current" {}

resource "aws_glue_catalog_database" "this" {
  catalog_id = data.aws_caller_identity.current.account_id
  name = "mcle_tf_db"
  tags = { env = "test" }
}

resource "aws_glue_catalog_table" "this" {
  catalog_id    = data.aws_caller_identity.current.account_id
  name          = "events"
  database_name = aws_glue_catalog_database.this.name
  table_type    = "EXTERNAL_TABLE"

  parameters = {
    classification = "json"
  }

  partition_keys {
    name = "year"
    type = "int"
  }

  storage_descriptor {
    location      = "s3://mcle-tf/events/"
    input_format  = "org.apache.hadoop.mapred.TextInputFormat"
    output_format = "org.apache.hadoop.hive.ql.io.HiveIgnoreKeyTextOutputFormat"

    ser_de_info {
      serialization_library = "org.openx.data.jsonserde.JsonSerDe"
    }

    columns {
      name = "id"
      type = "string"
    }
  }
}

resource "aws_glue_connection" "this" {
  catalog_id = data.aws_caller_identity.current.account_id
  name       = "mcle-tf-connection"

  connection_properties = {
    JDBC_CONNECTION_URL = "jdbc:postgresql://db.example.com:5432/app"
    USERNAME            = "app"
    PASSWORD            = "not-a-real-password"
  }
}
