# verifies(L1): aws/servicediscovery: CreateHttpNamespace, CreatePublicDnsNamespace, ListTagsForResource

resource "aws_service_discovery_http_namespace" "this" {
  name        = "mcle-tf"
  description = "test"
}

resource "aws_service_discovery_public_dns_namespace" "this" {
  name = "mcle-tf.example.test"
}
