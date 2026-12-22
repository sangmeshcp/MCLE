# 0051: Resource-scoped access in AWS, Azure, OCI and IBM Cloud

## Context

A grant scoped to one resource must allow that resource, deny its siblings, and be inherited from
its parents. Where MCLE cannot tell what a request is about, a policy that depends on it must not
allow. This records what was taken from the providers' documentation without being confirmed
against a live account, and what MCLE cannot judge.

## IBM Cloud

Unconfirmed `resourceType` values: `bucket`, `key`, `secret`, `secret-group`, `namespace`,
`resource-group`, and for resources under an instance or project the singular of the path's
collection (`environment`, `feature`, `app`). Which operations a Code Engine `serviceInstance`
(the project) and a Databases one (the deployment) cover is inferred from their paths.

Not judged, so a policy that needs them grants nothing: other attributes (`keyRing`, VPC
`instanceId` and the like), operators other than `stringEquals` and `stringMatch`, access
management tags, and time conditions. The instance of a collection call that names it in a header
(Key Protect, Secrets Manager, Object Storage bucket listing) is not known. Context-based
restrictions err the other way: what cannot be judged counts as matching.
