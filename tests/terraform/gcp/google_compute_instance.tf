# verifies(L1): gcp/compute: disks.get, images.get, instances.delete, instances.get, instances.insert

resource "google_compute_instance" "test" {
  name         = "mcle-vm"
  machine_type = "e2-micro"
  zone         = "us-central1-a"
  tags         = ["ssh"]

  boot_disk {
    initialize_params {
      image = "debian-cloud/debian-12"
    }
  }

  network_interface {
    network = "default"
    access_config {}
  }

  metadata = {
    env = "dev"
  }
}
