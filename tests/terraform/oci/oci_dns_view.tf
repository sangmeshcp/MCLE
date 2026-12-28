# verifies(L1): oci/dns: CreateView, DeleteView, GetView

resource "oci_dns_view" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-view"
  scope          = "PRIVATE"
}
