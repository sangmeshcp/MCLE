# Developer tools

CodeConnections, CodeBuild, CodeDeploy, CodePipeline and CodeArtifact are served as control
planes: definitions, tags and validation. Nothing here runs a build, a deployment or a pipeline,
and no operation reports that one ran. [CodeCommit](codecommit.md) has its own page.

## CodeConnections

Connections and hosts are made and stay `PENDING`, because no provider handshake can be completed
here. A connection made through the API in AWS is `PENDING` too until it is finished in the
console.

## CodeBuild

Build projects and source credentials are kept and validated. `StartBuild`, `StartBuildBatch` and
the retry operations are refused, so the build lists are always empty. Fleets, webhooks, report
groups, build badges and resource policies are not served.

## CodeDeploy

Applications, deployment groups and deployment configurations (AWS's own included) are kept and
validated. `CreateDeployment` is refused and `ListDeployments` is always empty.

## CodePipeline

Pipeline declarations are validated, versioned and tagged, and stage transitions can be disabled.
Creating a pipeline starts no execution, `StartPipelineExecution` is refused, and the execution
lists are empty.

## CodeArtifact

Domains, repositories, upstreams, external connections, permissions policies (stored, not
enforced) and tags. There are no package endpoints: `GetRepositoryEndpoint` and
`GetAuthorizationToken` are refused, so no package manager can publish to or install from a
repository, and `ListPackages` is empty.
