# verifies(L1): gcp/compute: healthChecks.insert, healthChecks.get, healthChecks.delete, backendServices.insert, backendServices.get, backendServices.delete
# verifies(L1): gcp/compute: urlMaps.insert, urlMaps.get, urlMaps.delete, targetHttpProxies.insert, targetHttpProxies.get, targetHttpProxies.delete
# verifies(L1): gcp/compute: globalForwardingRules.insert, globalForwardingRules.get, globalForwardingRules.delete

resource "google_compute_health_check" "test" {
  name = "mcle-hc"
  http_health_check {
    port = 80
  }
}

resource "google_compute_backend_service" "test" {
  name          = "mcle-backend"
  health_checks = [google_compute_health_check.test.id]
}

resource "google_compute_url_map" "test" {
  name            = "mcle-map"
  default_service = google_compute_backend_service.test.id
}

resource "google_compute_target_http_proxy" "test" {
  name    = "mcle-proxy"
  url_map = google_compute_url_map.test.id
}

resource "google_compute_global_forwarding_rule" "test" {
  name       = "mcle-rule"
  target     = google_compute_target_http_proxy.test.id
  port_range = "80"
}
