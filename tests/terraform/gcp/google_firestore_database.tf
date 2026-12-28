# verifies(L1): gcp/firestore: projects.databases.create, projects.databases.get, projects.databases.delete
# verifies(L1): gcp/firestore: projects.databases.collectionGroups.indexes.create, projects.databases.collectionGroups.indexes.get, projects.databases.collectionGroups.indexes.delete

resource "google_firestore_database" "test" {
  name            = "mcle-db"
  location_id     = "nam5"
  type            = "FIRESTORE_NATIVE"
  deletion_policy = "DELETE"
}

resource "google_firestore_index" "test" {
  database   = google_firestore_database.test.name
  collection = "users"
  fields {
    field_path = "a"
    order      = "ASCENDING"
  }
  fields {
    field_path = "b"
    order      = "DESCENDING"
  }
}
