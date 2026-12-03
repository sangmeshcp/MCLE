# verifies(L1): gcp/cloudkms: projects.locations.keyRings.create, projects.locations.keyRings.cryptoKeys.create, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.destroy, projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.list, projects.locations.keyRings.cryptoKeys.get, projects.locations.keyRings.cryptoKeys.patch, projects.locations.keyRings.get

resource "google_kms_key_ring" "r" {
  name     = "mcle-ring"
  location = "global"
}

resource "google_kms_crypto_key" "test" {
  name            = "mcle-key"
  key_ring        = google_kms_key_ring.r.id
  rotation_period = "7776000s"
  labels = {
    env = "dev"
  }
}
