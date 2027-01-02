# Azure Front Door

Front Door Standard and Premium through `Microsoft.Cdn`: profiles, endpoints, origin groups,
origins, routes, rule sets, rules and custom domains. This is the control plane only. **No
request is served**: nothing is routed, cached or probed, and endpoint host names do not
resolve.

- **Defaults** are filled in as Azure does: load balancing and affinity on an origin group;
  ports, priority, weight and certificate name check on an origin; protocols, forwarding
  protocol and redirect on a route.
- **Parents** must exist. A route also needs an origin group with at least one origin, and its
  rule sets and custom domains must belong to the same profile.
- **Conflicts.** Two routes on one endpoint cannot share a domain, protocol and path.
- **Delete.** An origin group, rule set or custom domain that a route names cannot be deleted.
  Deleting a parent deletes what is under it.
- **Custom domains** stay `Pending`; `refreshValidationToken` issues a new token. No
  certificate is issued, and customer certificates are refused.
- **Purge** checks its paths and does nothing, since nothing is cached.

Not implemented: security policies, secrets, log analytics, usage, migration, and classic CDN
endpoints (`Microsoft.Cdn/profiles/endpoints`). Front Door Classic
(`Microsoft.Network/frontDoors`) is handled by the generic resource service only.
