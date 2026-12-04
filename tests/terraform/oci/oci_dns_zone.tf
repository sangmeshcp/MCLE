# verifies(L1): oci/dns: CreateZone, DeleteZone, GetZone

resource "oci_dns_zone" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle.example.com"
  zone_type      = "PRIMARY"
}
