# Serverless Application Repository

Publish the account's own SAM or CloudFormation applications and deploy them:
`CreateApplication`, versions, `CreateCloudFormationTemplate` and
`CreateCloudFormationChangeSet`, which makes a CloudFormation change set for a stack named
`serverlessrepo-<name>`. Run the change set with `cloudformation:ExecuteChangeSet`.

```sh
aws serverlessrepo create-application --name queue --author me --description "a queue" \
  --semantic-version 1.0.0 --template-body file://template.yaml
aws serverlessrepo create-cloud-formation-change-set --application-id <arn> --stack-name demo
```

Parameters and required capabilities are read from the template. Template, license and readme
links point at MCLE and need no credentials.

## Differences from AWS

- There is no public repository: only applications this account created exist, and they cannot be
  shared.
- Templates are sent as `TemplateBody`; `TemplateUrl` is refused. A template from
  `CreateCloudFormationTemplate` expires after an hour.
- `ResourcesSupported` is always true; whether a stack deploys depends on the resource types
  CloudFormation in MCLE supports.
