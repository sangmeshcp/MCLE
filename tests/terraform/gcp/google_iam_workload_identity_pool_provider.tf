# verifies(L1): gcp/iam: projects.locations.workloadIdentityPools.create, projects.locations.workloadIdentityPools.delete, projects.locations.workloadIdentityPools.get, projects.locations.workloadIdentityPools.listAttestationRules, projects.locations.workloadIdentityPools.providers.create, projects.locations.workloadIdentityPools.providers.delete, projects.locations.workloadIdentityPools.providers.get

resource "google_iam_workload_identity_pool" "pool" {
  workload_identity_pool_id = "mcle-pool"
}

resource "google_iam_workload_identity_pool_provider" "test" {
  workload_identity_pool_id          = google_iam_workload_identity_pool.pool.workload_identity_pool_id
  workload_identity_pool_provider_id = "github"
  attribute_mapping = {
    "google.subject" = "assertion.sub"
  }
  attribute_condition = "assertion.repository_owner == \"mcle\""
  oidc {
    issuer_uri = "https://token.actions.githubusercontent.com"
  }
}
