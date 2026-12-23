# verifies(L1): oci/email: CreateSuppression, GetSuppression, DeleteSuppression
resource "oci_email_suppression" "s" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  email_address  = "tf-gone@gone.example"
}
