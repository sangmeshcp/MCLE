resource "google_kms_key_ring" "test" {
  name     = "mcle-ring"
  location = "global"
}
