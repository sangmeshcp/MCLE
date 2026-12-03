# verifies(L1): gcp/compute: images.get, instanceTemplates.delete, instanceTemplates.get, instanceTemplates.insert

resource "google_compute_instance_template" "test" {
  name         = "mcle-template"
  machine_type = "e2-micro"

  disk {
    source_image = "debian-cloud/debian-12"
    auto_delete  = true
    boot         = true
  }

  network_interface {
    network = "default"
  }
}
