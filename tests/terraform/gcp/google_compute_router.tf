resource "google_compute_network" "vpc" {
  name                    = "mcle-vpc"
  auto_create_subnetworks = false
}

resource "google_compute_router" "test" {
  name    = "mcle-router"
  region  = "us-central1"
  network = google_compute_network.vpc.id

  bgp {
    asn = 64514
  }
}
