# RFC 0002: Greedy path segments before literal suffixes

- Status: accepted (2026-12-02)
- Author: Sangamesh patil
- Affects: `mcle-sdk::route::match_path`, codegen path handling for OpenAPI `x-ms-skip-url-encoding` scope parameters

## Motivation

Azure extension resources hang off any ARM resource: role assignments, role definitions, locks,
diagnostic settings, policy assignments all use `/{scope}/providers/Microsoft.<Ns>/<type>/{name}`
where `{scope}` is a subscription, resource group or resource ID (several segments). GCP IAM
uses the same shape for `{resource=**}:setIamPolicy`. Today a greedy `{name+}` segment must be
the last one in a template; a template with a greedy segment followed by literals never matches,
so these APIs cannot be routed by their spec paths.

## Design

`match_path` accepts at most one greedy segment anywhere in a template. When the greedy segment
is followed by `k` more template segments, it consumes path segments `[i, len - k)` (at least
one) and the remaining template segments match the path's last `k` segments as usual.

Scoring: a literal segment scores 10 plus its length (previously a flat 10); params and greedy
segments are unchanged. Without this, ARM's generic `/subscriptions/{s}/resourcegroups/{rg}/providers/{resourcePath+}`
outscores `/{scope+}/providers/Microsoft.Authorization/roleAssignments/{name}` for resource-group
scopes, since both have three literals.

Codegen: an OpenAPI path parameter with `x-ms-skip-url-encoding: true` named `scope`,
`resourceId`, `roleAssignmentId` or `roleDefinitionId` (the ARM extension-resource convention)
becomes greedy (`{scope+}`).

## Alternatives

- **One route per scope shape** via `[extra_ops]`: invents op names absent from the spec, and
  resource-scope paths still collide with ARM's generic `{resourcePath+}` route.
- **Delegate from the ARM facade** when a resource path contains `/providers/Microsoft.Authorization/`:
  couples two services.

## Migration

Additive: templates with a non-final greedy segment never matched before. Existing route tables
behave identically.
