# verifies(L1): gcp/redis: projects.locations.instances.create, projects.locations.instances.delete, projects.locations.instances.get

resource "google_redis_instance" "test" {
  name           = "mcle-cache"
  tier           = "BASIC"
  memory_size_gb = 1
  region         = "us-central1"
  labels = {
    env = "dev"
  }
}
