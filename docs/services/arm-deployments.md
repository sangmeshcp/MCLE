# ARM template deployments

`PUT .../resourceGroups/{rg}/providers/Microsoft.Resources/deployments/{name}` deploys a JSON
template at resource group scope (RFC 0013). Every resource is created by a `PUT` to its own
service, as the caller of the deployment, so RBAC, injected faults and the coverage report
apply to each one. Azure CLI, the SDKs and Terraform's
`azurerm_resource_group_template_deployment` use this API.

A template that uses anything not listed here fails with `InvalidTemplateDeployment` or
`InvalidTemplate` before any resource is created, and counts as L0 in the coverage report
when it is something MCLE does not emulate.

## Resource types

The members in the second column become the body of the resource's `PUT`. MCLE checks those
names only: what is inside `properties` is handled by the service exactly as for a direct
call, so a property that the service ignores or does not act on is ignored here too.

| Type | Members |
|---|---|
| `Microsoft.Storage/storageAccounts` | `location`, `tags`, `properties`, `sku`, `kind`, `identity` |
| `Microsoft.Storage/storageAccounts/blobServices/containers` | `properties` |
| `Microsoft.ServiceBus/namespaces` | `location`, `tags`, `properties`, `sku`, `identity` |
| `Microsoft.ServiceBus/namespaces/queues` | `properties` |
| `Microsoft.ServiceBus/namespaces/topics` | `properties` |
| `Microsoft.ServiceBus/namespaces/topics/subscriptions` | `properties` |
| `Microsoft.EventHub/namespaces` | `location`, `tags`, `properties`, `sku`, `identity` |
| `Microsoft.EventHub/namespaces/eventhubs` | `properties` |
| `Microsoft.KeyVault/vaults` | `location`, `tags`, `properties` |
| `Microsoft.ManagedIdentity/userAssignedIdentities` | `location`, `tags` |
| `Microsoft.Resources/deployments` | `properties` (nested deployment) |

Every resource also takes `type`, `apiVersion`, `name`, `dependsOn`, `condition`, `copy`
(`name` and `count`), `comments` and `metadata`.

## Template language

- Sections: `$schema`, `contentVersion`, `apiProfile`, `parameters`, `variables`,
  `resources` (an array), `outputs`, `metadata`.
- Parameter types: `string`, `securestring`, `int`, `bool`, `object`, `secureobject`,
  `array`, with `defaultValue`, `allowedValues`, `minValue`, `maxValue`, `minLength` and
  `maxLength`. Secure values are not returned.
- Functions: `add`, `and`, `base64`, `bool`, `coalesce`, `concat`, `contains`, `copyIndex`,
  `createArray`, `createObject`, `deployment`, `div`, `empty`, `equals`, `false`, `first`,
  `format`, `greater`, `greaterOrEquals`, `guid`, `if`, `int`, `join`, `json`, `last`,
  `length`, `less`, `lessOrEquals`, `mod`, `mul`, `not`, `null`, `or`, `parameters`,
  `reference`, `replace`, `resourceGroup`, `resourceId`, `split`, `string`, `sub`,
  `subscription`, `substring`, `toLower`, `toUpper`, `trim`, `true`, `union`,
  `uniqueString`, `variables`.
- `reference` works for a resource declared in the same template, in resource bodies and
  outputs.
- A nested deployment needs an inline `template` and `Incremental` mode. A template that
  contains expressions needs `expressionEvaluationOptions.scope` set to `inner`. Nesting is
  limited to 5.

## Limits

- 800 resources; 256 parameters, variables and outputs each; values nested at most 64 deep.
- Expressions nest at most 64 deep, and at most 96 function calls may be under way across the
  variables they read.
- A template may build at most 4 MB of values, counting every function result and each copy of
  a resource body. `union` takes at most 10,000 array items.
- A sandbox holds at most 500 deployments (Azure keeps 800 per resource group).

## Operations

Create or update, get, check existence, list by resource group, delete (the history only),
cancel, validate, what-if, export template, and deployment operations (list and get).

- `Incremental` leaves resources that the template does not declare. `Complete` also deletes
  the group's other resources; its nested deployments must still be `Incremental`.
- A failed or cancelled deployment keeps what it created, as Azure does without
  `onErrorDeployment`.
- What-if does not compare properties: a resource is `Create`, `Deploy` or `Delete`.
- A deployment in progress when the state is exported carries on after import.

## Not supported

Subscription, management group and tenant scopes, `templateLink`, `parametersLink`,
`onErrorDeployment`, `debugSetting`, symbolic names (`languageVersion` 2.0), user-defined
functions and types, Key Vault parameter references, `copy` in properties, variables or
outputs, serial copy loops, `list*` functions, Bicep files (compile them with
`bicep build` first) and deployment stacks.

`uniqueString` and `guid` give stable values, but not the ones Azure computes.
