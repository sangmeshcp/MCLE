# verifies(L2): aws/codeconnections: CreateConnection, GetConnection, DeleteConnection, ListTagsForResource

resource "aws_codeconnections_connection" "this" {
  name          = "mcle-tf-connection"
  provider_type = "GitHub"
  tags          = { env = "test" }
}
