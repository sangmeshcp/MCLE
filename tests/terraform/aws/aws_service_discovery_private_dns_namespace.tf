# verifies(L1): aws/servicediscovery: CreatePrivateDnsNamespace, GetOperation, GetNamespace, DeleteNamespace
# verifies(L1): aws/servicediscovery: CreateService, GetService, DeleteService
# verifies(L1): aws/servicediscovery: RegisterInstance, GetInstance, DeregisterInstance

resource "aws_vpc" "this" {
  cidr_block = "10.0.0.0/16"
}

resource "aws_service_discovery_private_dns_namespace" "this" {
  name = "mcle-tf.local"
  vpc  = aws_vpc.this.id
  tags = { env = "test" }
}

resource "aws_service_discovery_service" "this" {
  name = "api"

  dns_config {
    namespace_id   = aws_service_discovery_private_dns_namespace.this.id
    routing_policy = "MULTIVALUE"

    dns_records {
      ttl  = 10
      type = "A"
    }
  }

  health_check_custom_config {
    failure_threshold = 1
  }
}

resource "aws_service_discovery_instance" "this" {
  service_id  = aws_service_discovery_service.this.id
  instance_id = "one"
  attributes = {
    AWS_INSTANCE_IPV4 = "10.0.0.5"
  }
}
