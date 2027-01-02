# Developer tools

CodeConnections, CodeBuild, CodeDeploy, CodePipeline and CodeArtifact are served as control
planes: definitions, tags and validation. Nothing here runs a build, a deployment or a pipeline,
and no operation reports that one ran. [CodeCommit](codecommit.md) has its own page.

## CodeConnections

Connections and hosts are made and stay `PENDING`, because no provider handshake can be completed
here. A connection made through the API in AWS is `PENDING` too until it is finished in the
console.
