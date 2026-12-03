resource "google_compute_disk" "test" {
  name = "mcle-disk"
  zone = "us-central1-a"
  type = "pd-balanced"
  size = 20
  labels = {
    env = "dev"
  }
}
