# verifies(L1): oci/artifacts: CreateContainerRepository, DeleteContainerRepository, GetContainerRepository

resource "oci_artifacts_container_repository" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle/app"
  is_public      = false
  is_immutable   = false

  readme {
    content = "# app"
    format  = "TEXT_MARKDOWN"
  }
}
