# verifies(L1): oci/dns: CreateSteeringPolicy, DeleteSteeringPolicy, GetSteeringPolicy

resource "oci_dns_steering_policy" "p" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-policy"
  template       = "CUSTOM"
}
