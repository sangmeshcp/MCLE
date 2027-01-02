# verifies(L2): oci/usage: CreateBudget, ListBudgets, GetBudget, UpdateBudget, DeleteBudget
# verifies(L2): oci/usage: CreateAlertRule, ListAlertRules, GetAlertRule, UpdateAlertRule, DeleteAlertRule
"""OCI Budgets with the OCI SDK."""
import uuid

import oci
import pytest
from test_oci_iam import TENANCY, signer

M = oci.budget.models


def test_budgets_and_alert_rules(mcle, tmp_path):
    cfg, sig = signer(tmp_path, "ocid1.user.oc1..admin")
    budgets = oci.budget.BudgetClient(cfg, signer=sig, service_endpoint=mcle,
                                      retry_strategy=oci.retry.NoneRetryStrategy())
    target = "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]

    def refused(call, status):
        with pytest.raises(oci.exceptions.ServiceError) as e:
            call()
        assert e.value.status == status, e.value

    made = budgets.create_budget(M.CreateBudgetDetails(
        compartment_id=TENANCY, display_name="team", amount=500.0, reset_period="MONTHLY",
        target_type="COMPARTMENT", targets=[target])).data
    assert (made.lifecycle_state, made.target_compartment_id, made.alert_rule_count, made.actual_spend) == (
        "ACTIVE", target, 0, None)
    assert made.id in [b.id for b in budgets.list_budgets(TENANCY).data]
    assert budgets.list_budgets(TENANCY, target_type="TAG").data == []
    refused(lambda: budgets.create_budget(M.CreateBudgetDetails(
        compartment_id=target, amount=1.0, reset_period="MONTHLY", targets=[target])), 400)
    refused(lambda: budgets.create_budget(M.CreateBudgetDetails(
        compartment_id=TENANCY, amount=0.0, reset_period="MONTHLY", targets=[target])), 400)
    updated = budgets.update_budget(made.id, M.UpdateBudgetDetails(amount=900.0)).data
    assert (updated.amount, updated.version, updated.display_name) == (900.0, 2, "team")

    rule = budgets.create_alert_rule(made.id, M.CreateAlertRuleDetails(
        type="ACTUAL", threshold=80.0, threshold_type="PERCENTAGE", recipients="ops@example.com")).data
    assert budgets.get_alert_rule(made.id, rule.id).data.threshold == 80.0
    assert budgets.get_budget(made.id).data.alert_rule_count == 1
    assert budgets.update_alert_rule(made.id, rule.id, M.UpdateAlertRuleDetails(
        threshold=90.0)).data.threshold == 90.0
    assert [r.id for r in budgets.list_alert_rules(made.id).data] == [rule.id]
    refused(lambda: budgets.get_alert_rule("ocid1.budget.oc1..other", rule.id), 404)
    budgets.delete_alert_rule(made.id, rule.id)
    assert budgets.list_alert_rules(made.id).data == []
    budgets.delete_budget(made.id)
    refused(lambda: budgets.get_budget(made.id), 404)
