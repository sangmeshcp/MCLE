# verifies(L1): oci/dns: CreateTsigKey, DeleteTsigKey, GetTsigKey

resource "oci_dns_tsig_key" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-key"
  algorithm      = "hmac-sha256"
  secret         = "c2VjcmV0c2VjcmV0"
}
