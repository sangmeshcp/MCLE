# verifies(L1): ibm/dnssvcs: create_dnszone, create_resource_record, delete_dnszone, delete_resource_record, get_dnszone, get_resource_record
# verifies(L1): ibm/globalcatalog: get_catalog_entry, get_child_objects, list_catalog_entries
# verifies(L1): ibm/globaltagging: search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/resourcecontroller: create_resource_instance, delete_resource_instance, get_resource_instance
# verifies(L1): ibm/resourcemanager: list_resource_groups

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

resource "ibm_dns_resource_record" "test" {
  instance_id = ibm_resource_instance.dns.guid
  zone_id     = ibm_dns_zone.zone.zone_id
  type        = "A"
  name        = "www"
  rdata       = "10.240.0.10"
  ttl         = 900
}
