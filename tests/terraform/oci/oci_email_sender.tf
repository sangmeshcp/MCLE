# verifies(L1): oci/email: CreateSender, GetSender, DeleteSender
resource "oci_email_sender" "s" {
  compartment_id = "ocid1.compartment.oc1..tfemail"
  email_address  = "tf@send.example"
}
