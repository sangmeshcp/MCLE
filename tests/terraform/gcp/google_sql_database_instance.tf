# verifies(L1): gcp/sql: sql.instances.delete, sql.instances.get, sql.instances.insert, sql.users.list

resource "google_sql_database_instance" "test" {
  name                = "mcle-db"
  database_version    = "POSTGRES_15"
  region              = "us-central1"
  deletion_protection = false

  settings {
    tier = "db-f1-micro"
    user_labels = {
      env = "dev"
    }
  }
}
