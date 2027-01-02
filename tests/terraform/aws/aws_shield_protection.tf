# verifies(L2): aws/shield: CreateSubscription, CreateProtection, DescribeProtection, DeleteProtection, ListTagsForResource

resource "aws_shield_subscription" "this" {
}

resource "aws_shield_protection" "this" {
  name         = "mcle-tf-protection"
  resource_arn = "arn:aws:cloudfront::000000000000:distribution/EMCLETF"
  tags         = { env = "test" }
  depends_on   = [aws_shield_subscription.this]
}
