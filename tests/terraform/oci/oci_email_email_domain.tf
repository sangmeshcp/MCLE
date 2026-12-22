# verifies(L1): oci/email: CreateEmailDomain, GetEmailDomain, DeleteEmailDomain
resource "oci_email_email_domain" "d" {
  compartment_id = "ocid1.compartment.oc1..tfemail"
  name           = "tf.example"
}
