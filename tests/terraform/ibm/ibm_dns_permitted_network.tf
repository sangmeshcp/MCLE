# verifies(L1): ibm/dnssvcs: create_dnszone, create_permitted_network, delete_dnszone, delete_permitted_network, get_dnszone, get_permitted_network
# verifies(L1): ibm/globalcatalog: get_catalog_entry, get_child_objects, list_catalog_entries
# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/resourcecontroller: create_resource_instance, delete_resource_instance, get_resource_instance
# verifies(L1): ibm/resourcemanager: list_resource_groups
# verifies(L1): ibm/vpc: create_vpc, delete_vpc, get_vpc, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_resource_instance" "dns" {
  name     = "mcle-dns"
  service  = "dns-svcs"
  plan     = "standard-dns"
  location = "global"
}

resource "ibm_dns_zone" "zone" {
  name        = "mcle.example.com"
  instance_id = ibm_resource_instance.dns.guid
  description = "MCLE zone"
  label       = "mcle"
}

resource "ibm_dns_permitted_network" "test" {
  instance_id = ibm_resource_instance.dns.guid
  zone_id     = ibm_dns_zone.zone.zone_id
  vpc_crn     = ibm_is_vpc.vpc.crn
  type        = "vpc"
}
