# verifies(L1): gcp/iam: projects.locations.workloadIdentityPools.create, projects.locations.workloadIdentityPools.delete, projects.locations.workloadIdentityPools.get, projects.locations.workloadIdentityPools.listAttestationRules

resource "google_iam_workload_identity_pool" "test" {
  workload_identity_pool_id = "mcle-pool"
  display_name              = "MCLE pool"
  description               = "created by terraform"
}
