# 0097 — Message brokers, DocumentDB and Neptune

Date: 2027-01-02 · Status: accepted

## Context

Amazon MQ, DocumentDB and Neptune need data servers. The images below are among those approved
as optional images that the user's container tool pulls, only with `--sidecars`. No container
engine was available while this was built: **no image was run**. The local tests use a stand-in
container CLI, so they show what MCLE asks of a container tool, not what an image does. Tests
against the real images are in the `sidecars` CI job and had not run when this was written. No
MongoDB client is among the test requirements, so DocumentDB is only checked with a `hello`.

## DocumentDB and Neptune live in the RDS service

Their APIs are the RDS API: endpoint, signing name `rds`, version 2014-10-31. Nothing in a
request identifies the product; only `CreateDBCluster` and `CreateDBInstance` carry `Engine`,
and the Describe, Modify and Delete calls do not. A separate crate could not be routed to, so
`docdb` and `neptune` are engines of `services/aws/rds`, as the three are one API on AWS.
Aurora and RDS behaviour is unchanged. Listing clusters returns every engine, with the `engine`
filter to narrow it.

## Images and settings

Taken from each project's own sources.

| Server | Image | Used from the sources |
|---|---|---|
| ActiveMQ | `apache/activemq:5.19.13` | `assembly/src/docker` of tag activemq-5.19.13: ports, `conf` path, `simpleAuthenticationPlugin`, `users.properties` |
| RabbitMQ | `rabbitmq:4.2-management-alpine`, `3.13-management-alpine` | docker-library/docs: `RABBITMQ_DEFAULT_USER`, `RABBITMQ_DEFAULT_PASS` |
| DocumentDB | `ghcr.io/documentdb/documentdb/documentdb-local:pg17-1.3.0` | `documentdb-local/scripts` of tag v1.3-0: `USERNAME`, `PASSWORD`, port 10260, TLS mode `allowTLS`, and the usage-reporting switches |
| Neptune | `arcadedata/arcadedb:26.12.1` | Dockerfile, `server.sh` (`ARCADEDB_SETTINGS`), Gremlin and Bolt plugin classes, Gremlin server configuration, the `/api/v1/ready` handler |

- documentdb-local always starts with `DOCUMENTDB_USAGE_TELEMETRY=false`, `NO_ANALYTICS=1`,
  `DO_NOT_TRACK=1` and `ENABLE_TELEMETRY=false`; tests check what is passed.
- Neptune clusters have no master user, but ArcadeDB's Gremlin plugin requires
  authentication. The root password is the fixed, documented `mcle-neptune-local`. It guards a
  loopback-only local database and is not a secret.
- ActiveMQ users are written by a script sent on standard input to `exec`, so passwords are
  never on a command line. The broker then restarts on the same host ports.
- The 5.19 image listens for OpenWire alone. The same script replaces its connector list with the
  five protocols Amazon MQ serves.
- Amazon MQ applies ActiveMQ user changes at reboot, so MCLE has to keep broker user passwords
  in its state. Responses never include them.
- Broker configurations are Amazon MQ's XML or Cuttlefish text and are not what these images
  read. They are stored and not applied, and a changed one is refused while a server would run.

## Unconfirmed

The `sidecars` CI job first ran these images on 2027-01-02. It confirmed that documentdb-local
answers plain connections, that ArcadeDB has the database, openCypher and Gremlin, and that RabbitMQ
takes its user.

- [VERIFY] documentdb-local accepts any username MCLE accepts as a master user: no test signs in.
- [VERIFY] the ActiveMQ web console accepts the users written to `users.properties` and
  `groups.properties`, and ArcadeDB's Gremlin and Bolt ports accept clients.
- [VERIFY] the engine versions MCLE lists for Amazon MQ and Neptune match the services' current
  ones, and the Gremlin version of Neptune is close enough to ArcadeDB's for clients.

## Not done

Azure Cosmos DB for MongoDB was considered on the DocumentDB image. It needs connection strings
whose username is the account name and whose password is an account key, neither confirmed to be
accepted by the image, and databases and collections made through ARM would not appear on the
server. It stays control plane only.
