# Amplify Hosting

Apps, branches, backend environments, webhooks and tags, for code and Terraform that manage
Amplify. They are records: **nothing is built or hosted**.

```sh
aws amplify create-app --name site
aws amplify create-branch --app-id <appId> --branch-name main
```

## Differences from AWS

- Repositories are not read. Access and OAuth tokens are accepted and not kept.
- `defaultDomain` has AWS's form and serves nothing. Jobs, deployments and domain associations
  are not implemented.
- A webhook's address is on MCLE and answers that no job was started.
- Basic auth is refused, as there is no site to protect.
