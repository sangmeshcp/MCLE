# verifies(L1): aws/route53: ChangeResourceRecordSets, CreateHostedZone, DeleteHostedZone, GetChange, GetHostedZone, ListResourceRecordSets, ListTagsForResource

resource "aws_route53_zone" "z" {
  name = "mcle-rec.example.com"
}

resource "aws_route53_record" "this" {
  zone_id = aws_route53_zone.z.zone_id
  name    = "www.mcle-rec.example.com"
  type    = "A"
  ttl     = 300
  records = ["192.0.2.10", "192.0.2.11"]
}
