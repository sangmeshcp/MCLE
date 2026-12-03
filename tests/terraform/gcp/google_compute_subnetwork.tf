# verifies(L1): gcp/compute: networks.delete, networks.get, networks.insert, subnetworks.delete, subnetworks.get, subnetworks.insert

resource "google_compute_network" "vpc" {
  name                    = "mcle-vpc"
  auto_create_subnetworks = false
}

resource "google_compute_subnetwork" "test" {
  name                     = "mcle-subnet"
  network                  = google_compute_network.vpc.id
  ip_cidr_range            = "10.10.0.0/24"
  region                   = "us-central1"
  private_ip_google_access = true

  secondary_ip_range {
    range_name    = "pods"
    ip_cidr_range = "10.20.0.0/16"
  }
}
