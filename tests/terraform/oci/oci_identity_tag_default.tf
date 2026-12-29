# verifies(L1): oci/identity: CreateTagDefault, DeleteTagDefault, GetTagDefault

resource "oci_identity_tag_namespace" "ns" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-defaults"
  description    = "d"
}

resource "oci_identity_tag" "t" {
  tag_namespace_id = oci_identity_tag_namespace.ns.id
  name             = "owner"
  description      = "d"
}

resource "oci_identity_tag_default" "test" {
  compartment_id    = "ocid1.tenancy.oc1..mcle"
  tag_definition_id = oci_identity_tag.t.id
  value             = "team"
}
