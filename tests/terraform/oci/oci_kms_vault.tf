# verifies(L1): oci/kms: CreateVault, GetVault, ScheduleVaultDeletion

resource "oci_kms_vault" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-vault"
  vault_type     = "DEFAULT"
}
