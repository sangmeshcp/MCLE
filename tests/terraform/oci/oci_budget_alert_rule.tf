# verifies(L1): oci/usage: CreateBudget, GetBudget, DeleteBudget, CreateAlertRule, GetAlertRule, DeleteAlertRule
resource "oci_budget_budget" "b" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  amount         = 500
  reset_period   = "MONTHLY"
  display_name   = "mcle-budget"
  target_type    = "COMPARTMENT"
  targets        = ["ocid1.compartment.oc1..mcle"]
}

resource "oci_budget_alert_rule" "r" {
  budget_id      = oci_budget_budget.b.id
  type           = "ACTUAL"
  threshold      = 80
  threshold_type = "PERCENTAGE"
  recipients     = "ops@example.com"
}
