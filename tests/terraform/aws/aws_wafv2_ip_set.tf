# verifies(L1): aws/wafv2: CreateIPSet, GetIPSet, ListTagsForResource, DeleteIPSet

resource "aws_wafv2_ip_set" "this" {
  name               = "mcle-blocked"
  description        = "Blocked addresses"
  scope              = "REGIONAL"
  ip_address_version = "IPV4"
  addresses          = ["192.0.2.0/24", "198.51.100.7/32"]
  tags               = { env = "test" }
}
