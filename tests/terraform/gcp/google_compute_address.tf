resource "google_compute_address" "test" {
  name   = "mcle-ip"
  region = "us-central1"
  labels = {
    env = "dev"
  }
}
