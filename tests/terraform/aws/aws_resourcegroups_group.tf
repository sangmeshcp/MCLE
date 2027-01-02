# verifies(L1): aws/resourcegroups: CreateGroup, GetGroup, GetGroupQuery, GetGroupConfiguration
# verifies(L1): aws/resourcegroups: GetTags, DeleteGroup

resource "aws_resourcegroups_group" "this" {
  name        = "mcle-tf"
  description = "tagged for test"

  resource_query {
    query = jsonencode({
      ResourceTypeFilters = ["AWS::AllSupported"]
      TagFilters          = [{ Key = "env", Values = ["test"] }]
    })
  }

  tags = { env = "test" }
}
