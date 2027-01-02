# verifies(L2): aws/costexplorer: CreateCostCategoryDefinition, DescribeCostCategoryDefinition, DeleteCostCategoryDefinition, ListTagsForResource

resource "aws_ce_cost_category" "this" {
  name         = "mcle-tf-category"
  rule_version = "CostCategoryExpression.v1"

  rule {
    value = "compute"
    rule {
      dimension {
        key           = "SERVICE_CODE"
        values        = ["AmazonEC2"]
        match_options = ["EQUALS"]
      }
    }
  }

  tags = { env = "test" }
}
