# verifies(L1): oci/dns: CreateSteeringPolicyAttachment, DeleteSteeringPolicyAttachment, GetSteeringPolicyAttachment

resource "oci_dns_steering_policy" "p" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-policy"
  template       = "CUSTOM"
}

resource "oci_dns_zone" "z" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "steer.test"
  zone_type      = "PRIMARY"
}

resource "oci_dns_steering_policy_attachment" "test" {
  steering_policy_id = oci_dns_steering_policy.p.id
  zone_id            = oci_dns_zone.z.id
  domain_name        = "www.steer.test"
}
