# verifies(L1): gcp/iamv2: policies.createPolicy, policies.get, policies.delete

resource "google_iam_deny_policy" "test" {
  parent       = urlencode("cloudresourcemanager.googleapis.com/projects/mcle-project")
  name         = "mcle-deny"
  display_name = "No prod secret deletes"
  rules {
    description = "prod secrets"
    deny_rule {
      denied_principals  = ["principalSet://goog/public:all"]
      denied_permissions = ["secretmanager.googleapis.com/secrets.delete"]
      denial_condition {
        title      = "prod"
        expression = "resource.name.startsWith('projects/mcle-project/secrets/prod-')"
      }
    }
  }
}
