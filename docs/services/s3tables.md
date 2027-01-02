# S3 Tables

The `s3tables` service is the control plane of Amazon S3 Tables: table buckets, namespaces and
Iceberg tables, with their encryption and maintenance settings, metadata location and tags.

No table data is held. `CreateTable` returns a warehouse location but writes no Iceberg metadata,
there is no Iceberg REST catalog, and nothing compacts or cleans up.
`UpdateTableMetadataLocation` records the location an engine gives, checking the `versionToken`.

Resource policies, replication, metrics, logging, storage classes, record expiration and table
migrations are not implemented.
