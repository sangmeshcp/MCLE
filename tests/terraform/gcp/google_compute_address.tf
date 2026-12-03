# verifies(L1): gcp/compute: addresses.delete, addresses.get, addresses.insert, addresses.setLabels

resource "google_compute_address" "test" {
  name   = "mcle-ip"
  region = "us-central1"
  labels = {
    env = "dev"
  }
}
