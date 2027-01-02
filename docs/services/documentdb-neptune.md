# Amazon DocumentDB and Amazon Neptune

Both products are managed through the RDS API: same endpoint, signing name and version. MCLE
serves them as the `docdb` and `neptune` engines of its RDS service, so the `docdb` and
`neptune` clients and the Terraform `aws_docdb_*` and `aws_neptune_*` resources work
unchanged. As on AWS, `DescribeDBClusters` lists clusters of every engine; filter by `engine`
to see one product's. Their calls are reported under `rds`.

Without `--sidecars` a cluster is a record and its endpoints resolve to nothing.

## Data with `--sidecars`

Each cluster is one container, shared by its instances and published on `127.0.0.1` without
TLS. The images are pulled by your container tool, not shipped with MCLE. MCLE's tests use a
stand-in container tool: neither image has been run with it.

### DocumentDB

`ghcr.io/documentdb/documentdb/documentdb-local:pg17-1.3.0`, with usage reporting switched
off. It is the DocumentDB project's MongoDB-compatible server, not Amazon DocumentDB: which
operators and indexes work differs. Connect with the cluster's master user:

```
mongodb://app:<password>@127.0.0.1:<port>/?directConnection=true
```

### Neptune

`arcadedata/arcadedb:26.12.1` stands in for Neptune. The cluster port speaks Gremlin:

```
ws://127.0.0.1:<port>/gremlin
```

Neptune clients send no password; this server wants user `root`, password
`mcle-neptune-local`. The traversal source is `g`. MCLE logs, for each cluster, two further
addresses: Bolt for openCypher, and ArcadeDB's HTTP API
(`/api/v1/command/graph`). Neptune's own `/openCypher` and `/gremlin` HTTP endpoints,
SPARQL, the bulk loader and IAM database authentication are not available.

Override an image with `MCLE_SIDECAR_IMAGE_DOCUMENTDB` or `MCLE_SIDECAR_IMAGE_ARCADEDB`.
