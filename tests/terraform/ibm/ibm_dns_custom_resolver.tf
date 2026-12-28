# verifies(L1): ibm/dnssvcs: create_custom_resolver, get_custom_resolver, update_custom_resolver, delete_custom_resolver
# verifies(L1): ibm/dnssvcs: create_forwarding_rule, get_forwarding_rule, delete_forwarding_rule

resource "ibm_resource_instance" "dns" {
  name     = "mcle-dns-cr"
  service  = "dns-svcs"
  plan     = "standard-dns"
  location = "global"
}

resource "ibm_is_vpc" "vpc" {
  name = "mcle-dns-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-dns-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 16
}

resource "ibm_dns_custom_resolver" "test" {
  name              = "mcle-resolver"
  instance_id       = ibm_resource_instance.dns.guid
  high_availability = false
  enabled           = true

  locations {
    subnet_crn = ibm_is_subnet.subnet.crn
    enabled    = true
  }
}

resource "ibm_dns_custom_resolver_forwarding_rule" "test" {
  instance_id = ibm_resource_instance.dns.guid
  resolver_id = ibm_dns_custom_resolver.test.custom_resolver_id
  type        = "zone"
  match       = "corp.example.com"
  forward_to  = ["10.0.0.1"]
}
