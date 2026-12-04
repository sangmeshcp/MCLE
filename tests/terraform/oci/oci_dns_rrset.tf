# verifies(L1): oci/dns: CreateZone, DeleteRRSet, DeleteZone, GetRRSet, GetZone, PatchRRSet

resource "oci_dns_zone" "zone" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle.example.com"
  zone_type      = "PRIMARY"
}

resource "oci_dns_rrset" "test" {
  zone_name_or_id = oci_dns_zone.zone.id
  domain          = "www.mcle.example.com"
  rtype           = "A"

  items {
    domain = "www.mcle.example.com"
    rtype  = "A"
    rdata  = "192.0.2.10"
    ttl    = 300
  }

  items {
    domain = "www.mcle.example.com"
    rtype  = "A"
    rdata  = "192.0.2.11"
    ttl    = 300
  }
}
