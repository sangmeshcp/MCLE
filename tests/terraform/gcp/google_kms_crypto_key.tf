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
