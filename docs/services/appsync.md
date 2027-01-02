# AppSync GraphQL APIs

The `appsync` service keeps GraphQL APIs, their schemas, API keys, data sources, resolvers,
functions and types. Each API's GraphQL endpoint really executes queries and mutations.

## Endpoint

`GetGraphqlApi` returns `uris.GRAPHQL`. On loopback it is
`http://<apiId>.appsync-api.localhost:<port>/graphql`. The same endpoint is reachable without
name resolution at `http://localhost:<port>/_aws-graphql/<apiId>/graphql`, and under the host
`<apiId>.appsync-api.<region>.amazonaws.com`.

```bash
curl "$AWS_ENDPOINT_URL/_aws-graphql/$API_ID/graphql" \
  -H "x-api-key: $API_KEY" -d '{"query": "{ note(id: \"1\") { text } }"}'
```

## Resolvers

Resolvers and functions are written for the `APPSYNC_JS` runtime, which MCLE runs in Node.js
(`MCLE_NODE` chooses the binary). Unit and pipeline resolvers work, as does a Lambda data source
with no code (a direct Lambda resolver).

| Data source | Request objects |
|---|---|
| `NONE` | `payload` |
| `AWS_LAMBDA` | `Invoke`, including `invocationType: "Event"` |
| `AMAZON_DYNAMODB` | `GetItem`, `PutItem`, `UpdateItem`, `DeleteItem`, `Query`, `Scan`, `BatchGetItem`, `BatchPutItem`, `BatchDeleteItem` |

Calls to DynamoDB and Lambda are made as the data source's service role, so with
`--iam enforce` the role needs the permissions.

From `@aws-appsync/utils`, `util` (identifiers, errors, type tests, time, string, math,
`util.dynamodb` and the two `util.transform` expression builders) and `runtime.earlyReturn` are
available, and so are the `get`, `put`, `update`, `remove`, `query` and `scan` helpers of
`@aws-appsync/utils/dynamodb`. Code that uses what `APPSYNC_JS` does not allow (`try`, `while`,
`for(;;)`, `++`, `async` and the like) is refused when the resolver is saved.

## Authorization

API key, IAM (checked for each field as `appsync:GraphQL` on
`.../apis/<apiId>/types/<type>/fields/<field>`), Cognito user pools of this emulator, and Lambda
authorizers, with additional providers and the `@aws_*` schema directives.

## Not supported

VTL mapping templates, subscriptions, OpenID Connect, other data source types, caching,
batching, custom domain names and the Event APIs. Each is refused rather than ignored.
