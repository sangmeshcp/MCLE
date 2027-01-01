# verifies(L1): aws/ram: CreateResourceShare, GetResourceShares, DeleteResourceShare
# verifies(L1): aws/ram: ListResourceSharePermissions, AssociateResourceShare, DisassociateResourceShare
# verifies(L1): aws/ram: GetResourceShareAssociations

data "aws_region" "current" {}
data "aws_caller_identity" "current" {}

resource "aws_ram_resource_share" "this" {
  name                      = "mcle-tf"
  allow_external_principals = true
  tags                      = { env = "test" }
}

resource "aws_ram_principal_association" "this" {
  principal          = "222222222222"
  resource_share_arn = aws_ram_resource_share.this.arn
}

resource "aws_vpc" "this" {
  cidr_block = "10.0.0.0/16"
}

resource "aws_subnet" "this" {
  vpc_id     = aws_vpc.this.id
  cidr_block = "10.0.1.0/24"
}

resource "aws_ram_resource_association" "this" {
  resource_arn       = aws_subnet.this.arn
  resource_share_arn = aws_ram_resource_share.this.arn
}
