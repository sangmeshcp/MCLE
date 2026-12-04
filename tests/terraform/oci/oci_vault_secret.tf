# verifies(L1): oci/kms: CreateKey, CreateVault, GetKey, GetVault, ScheduleKeyDeletion, ScheduleVaultDeletion
# verifies(L1): oci/vault: CreateSecret, GetSecret, ScheduleSecretDeletion

resource "oci_kms_vault" "vault" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-vault"
  vault_type     = "DEFAULT"
}

resource "oci_kms_key" "key" {
  compartment_id      = "ocid1.tenancy.oc1..mcle"
  display_name        = "mcle-key"
  management_endpoint = oci_kms_vault.vault.management_endpoint

  key_shape {
    algorithm = "AES"
    length    = 32
  }
}

resource "oci_vault_secret" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  vault_id       = oci_kms_vault.vault.id
  key_id         = oci_kms_key.key.id
  secret_name    = "mcle-db-password"
  description    = "MCLE secret"

  secret_content {
    content_type = "BASE64"
    content      = base64encode("s3cret")
    name         = "v1"
  }
}
