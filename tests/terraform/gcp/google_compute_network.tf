resource "google_compute_network" "test" {
  name                    = "mcle-vpc"
  auto_create_subnetworks = false
  routing_mode            = "GLOBAL"
}
