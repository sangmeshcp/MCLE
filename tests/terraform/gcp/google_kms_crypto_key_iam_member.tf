# verifies(L1): gcp/cloudkms: projects.locations.keyRings.create, projects.locations.keyRings.cryptoKeys.create, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.destroy, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.list, projects.locations.keyRings.cryptoKeys.get, projects.locations.keyRings.cryptoKeys.getIamPolicy, projects.locations.keyRings.cryptoKeys.setIamPolicy, projects.locations.keyRings.get

resource "google_kms_key_ring" "r" {
  name     = "mcle-ring"
  location = "global"
}

resource "google_kms_crypto_key" "k" {
  name     = "mcle-key"
  key_ring = google_kms_key_ring.r.id
}

resource "google_kms_crypto_key_iam_member" "test" {
  crypto_key_id = google_kms_crypto_key.k.id
  role          = "roles/cloudkms.cryptoKeyEncrypterDecrypter"
  member        = "user:dev@example.com"
}
