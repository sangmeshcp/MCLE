# verifies(L2): aws/glacier: CreateVault, DescribeVault, DeleteVault, ListTagsForVault, AddTagsToVault, SetVaultNotifications, GetVaultNotifications, SetVaultAccessPolicy, GetVaultAccessPolicy

resource "aws_sns_topic" "this" {
  name = "mcle-tf-vault"
}

resource "aws_glacier_vault" "this" {
  name = "mcle-tf-vault"

  notification {
    sns_topic = aws_sns_topic.this.arn
    events    = ["ArchiveRetrievalCompleted", "InventoryRetrievalCompleted"]
  }

  access_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = "*", Action = "glacier:DescribeVault", Resource = "*" }]
  })

  tags = { env = "test" }
}
