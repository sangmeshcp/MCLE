# verifies(L1): gcp/compute: networks.delete, networks.get, networks.insert, routers.delete, routers.get, routers.insert, routers.patch

resource "google_compute_network" "vpc" {
  name                    = "mcle-vpc"
  auto_create_subnetworks = false
}

resource "google_compute_router" "router" {
  name    = "mcle-router"
  region  = "us-central1"
  network = google_compute_network.vpc.id
}

resource "google_compute_router_nat" "test" {
  name                               = "mcle-nat"
  router                             = google_compute_router.router.name
  region                             = "us-central1"
  nat_ip_allocate_option             = "AUTO_ONLY"
  source_subnetwork_ip_ranges_to_nat = "ALL_SUBNETWORKS_ALL_IP_RANGES"
}
