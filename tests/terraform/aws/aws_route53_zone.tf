# verifies(L1): aws/route53: ChangeTagsForResource, CreateHostedZone, DeleteHostedZone, GetChange, GetHostedZone, ListTagsForResource

resource "aws_route53_zone" "this" {
  name    = "mcle-tf.example.com"
  comment = "mcle"
  tags    = { env = "test" }
}
