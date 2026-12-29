# verifies(L1): gcp/discoveryengine: projects.locations.collections.dataStores.create, projects.locations.collections.dataStores.get, projects.locations.collections.engines.create, projects.locations.collections.engines.get, projects.locations.collections.engines.delete

resource "google_discovery_engine_data_store" "docs" {
  location          = "global"
  data_store_id     = "mcle-tf-docs"
  display_name      = "docs"
  industry_vertical = "GENERIC"
  content_config    = "NO_CONTENT"
  solution_types    = ["SOLUTION_TYPE_SEARCH"]
}

resource "google_discovery_engine_search_engine" "search" {
  engine_id      = "mcle-tf-search"
  collection_id  = "default_collection"
  location       = google_discovery_engine_data_store.docs.location
  display_name   = "search"
  data_store_ids = [google_discovery_engine_data_store.docs.data_store_id]
  search_engine_config {}
}
