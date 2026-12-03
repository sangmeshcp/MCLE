# verifies(L1): oci/identity: CreateTagNamespace, DeleteTagNamespace, GetTagNamespace, UpdateTagNamespace

resource "oci_identity_tag_namespace" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-ns"
  description    = "MCLE test namespace"
}
