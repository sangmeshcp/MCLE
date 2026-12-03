# verifies(L1): gcp/compute: firewalls.delete, firewalls.get, firewalls.insert, networks.delete, networks.get, networks.insert

resource "google_compute_network" "vpc" {
  name                    = "mcle-vpc"
  auto_create_subnetworks = false
}

resource "google_compute_firewall" "test" {
  name          = "mcle-allow-ssh"
  network       = google_compute_network.vpc.name
  source_ranges = ["10.0.0.0/8"]
  target_tags   = ["ssh"]

  allow {
    protocol = "tcp"
    ports    = ["22"]
  }
}
