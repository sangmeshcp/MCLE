# verifies(L1): aws/cloudfront: CreateKeyValueStore, DescribeKeyValueStore, DeleteKeyValueStore

resource "aws_cloudfront_key_value_store" "this" {
  name    = "mcle-tf-kvs"
  comment = "redirect table"
}

output "kvs_arn" {
  value = aws_cloudfront_key_value_store.this.arn
}
