# verifies(L1): gcp/file: projects.locations.instances.create, projects.locations.instances.get, projects.locations.instances.delete

resource "google_filestore_instance" "share" {
  name     = "mcle-filestore"
  location = "us-central1-b"
  tier     = "BASIC_HDD"
  labels   = { env = "test" }
  file_shares {
    name        = "share1"
    capacity_gb = 1024
    nfs_export_options {
      ip_ranges   = ["10.0.0.0/24"]
      access_mode = "READ_WRITE"
      squash_mode = "NO_ROOT_SQUASH"
    }
  }
  networks {
    network = "default"
    modes   = ["MODE_IPV4"]
  }
}
