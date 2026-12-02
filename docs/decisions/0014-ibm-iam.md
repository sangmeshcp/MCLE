# 0014 — IBM Cloud IAM (DESIGN.md §9.2–9.3)

Date: 2026-12-02 · Status: accepted

## Decision

- `ibm/iamidentity` gains service IDs, API keys and trusted profiles; `ibm/iamaccessgroups` and
  `ibm/iampolicymanagement` are new (L2, MCLE-authored excerpts verified against IBM's API docs).
  API keys created through the API authenticate as their owner at `/identity/token`.
- `mcle_cloud_ibm::access::IbmEvaluator`: a policy applies when a subject is the caller's
  `iam_id` or one of its access groups, and its `accountId`/`serviceName` attributes match
  (`serviceName` against the action's service prefix). Viewer/Reader grant read verbs,
  Operator/Editor/Writer add writes except IAM administration, Administrator/Manager grant all.
  A sandbox with no policies allows all.

## Not yet

Resource-group, instance and tag attributes, custom roles, access group rules, policy
templates, `If-Match` enforcement.
