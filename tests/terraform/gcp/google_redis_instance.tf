resource "google_redis_instance" "test" {
  name           = "mcle-cache"
  tier           = "BASIC"
  memory_size_gb = 1
  region         = "us-central1"
  labels = {
    env = "dev"
  }
}
