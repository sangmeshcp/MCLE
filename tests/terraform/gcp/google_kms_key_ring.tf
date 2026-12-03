# verifies(L1): gcp/cloudkms: projects.locations.keyRings.create, projects.locations.keyRings.get

resource "google_kms_key_ring" "test" {
  name     = "mcle-ring"
  location = "global"
}
