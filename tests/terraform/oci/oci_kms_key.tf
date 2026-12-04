# verifies(L1): oci/kms: CreateKey, CreateVault, GetKey, GetVault, ScheduleKeyDeletion, ScheduleVaultDeletion

resource "oci_kms_vault" "vault" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-vault"
  vault_type     = "DEFAULT"
}

resource "oci_kms_key" "test" {
  compartment_id      = "ocid1.tenancy.oc1..mcle"
  display_name        = "mcle-key"
  management_endpoint = oci_kms_vault.vault.management_endpoint

  key_shape {
    algorithm = "AES"
    length    = 32
  }
}
