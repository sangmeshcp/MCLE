# Azure Resource Graph

`POST /providers/Microsoft.ResourceGraph/resources` answers queries over the Azure Resource
Manager resources MCLE holds, whichever service created them.

```sh
curl -sX POST "$AZURE_RESOURCE_MANAGER_ENDPOINT/providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"query": "Resources | where type =~ \"Microsoft.Compute/virtualMachines\" | summarize count() by location"}'
```

The request takes `query`, `subscriptions` (all subscriptions when left out) and `options`
(`resultFormat` `objectArray` or `table`, `$top` up to 1000, `$skip`, `$skipToken`).

## Tables

- `Resources`: every resource with a location. Child resources without one, such as DNS record
  sets or role assignments, are not listed.
- `ResourceContainers`: subscriptions and resource groups.

Columns: `id`, `name`, `type`, `tenantId`, `kind`, `location`, `resourceGroup`,
`subscriptionId`, `managedBy`, `sku`, `plan`, `properties`, `tags`, `identity`, `zones`,
`extendedLocation`. `type`, `location` and `resourceGroup` are lower case, as Resource Graph
returns them, so compare them with `=~` or with lower-case text. Passwords, keys, connection
strings and other secrets are left out.

## Query language

A table name, then any of these operators, separated by `|`:

| Operator | Notes |
|---|---|
| `where <condition>` | |
| `project a, name = expression, properties.sku.name` | an unnamed path is called `properties_sku_name` |
| `extend name = expression` | |
| `summarize [n =] count() [by ...]` | `count()` is the only aggregation |
| `order by` / `sort by key [asc\|desc] [nulls first\|last]` | descending by default; strings sort ordinally |
| `take n`, `limit n`, `top n by key` | |
| `distinct a, b` | column names |
| `count` | |

Expressions:

- Comparisons `==`, `!=`, `=~`, `!~`, `<`, `<=`, `>`, `>=` (numbers only for ordering).
- `contains`, `has`, `startswith`, `endswith`, each with `!` and `_cs` forms.
- `in`, `!in`, `in~`, `!in~` with a list of literals.
- `and`, `or`, `not()`.
- `tolower()`, `toupper()`, `tostring()`, `toint()`, `tolong()`, `strcat()`, `array_length()`,
  `isnull()`, `isnotnull()`, `isempty()`, `isnotempty()`.
- Paths into `properties`, `tags` and the other dynamic columns: `properties.a.b`,
  `tags['cost-center']`, `zones[0]`.

Everything else is refused with `InvalidQuery`: other tables, `join`, `union`, `mv-expand`,
`let`, other functions and aggregations, arithmetic. As in Resource Graph, a dynamic value
has to be cast (`tostring()`, `toint()`) before it is a group key, sort key or `distinct`
column.

## Paging and access

A result larger than a page carries a `$skipToken` when the query keeps the `id` column and does
not limit its own rows with `take`, `limit` or `top`; otherwise `resultTruncated` is `"true"`.

Once a sandbox has role assignments and IAM is enforced, a caller only sees the rows it may
read.

## Limits

- Properties a service computes only when a resource is read do not appear, except the power
  state of virtual machines (`properties.extended.instanceView.powerState.code`).
- Management group scope, facets and saved queries are not implemented.
