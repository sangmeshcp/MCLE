# 0098: Spark, Flink, Airflow and Trino behind EMR, Glue, Managed Flink, MWAA and Athena

Date: 2027-01-02. The owner approved the Apache Spark, Flink, Airflow and Trino images as
optional images the user's own container tool pulls, only with `--sidecars`. AWS's Glue and EMR
images were not approved, and `awsglue` is not available. Image licences are in 0059.

No real image was run while this was built: the tests use the stand-in container CLI, which
proves what MCLE asks of a container tool and what the API reports. The `sidecars` CI job runs
Spark, Flink and Airflow for real (`tests/sdk/test_analytics_real.py`); Trino runs there only
when asked for by hand. Items marked [VERIFY] below are unconfirmed until those runs pass.

## Choices

- **Spark** `spark:3.5.10-python3` (`MCLE_SPARK_IMAGE`), one container per EMR step or Glue run,
  `local[*]`. MCLE reads the script and dependency files from its S3 and mounts them. The image
  has neither `hadoop-aws` [VERIFY] nor `boto3` [VERIFY]; nothing is downloaded, and a job that
  needs them fails with a message.
- **Flink** `flink:1.20-java17` and `flink:2.2.2-java17` (`MCLE_FLINK_IMAGE`): `standalone-job`
  and `taskmanager` containers sharing a network, the jar in `/opt/flink/usrlib`, property groups
  in `/etc/flink/application_properties.json`. An application is `RUNNING` when its containers
  are; Flink's own log is not read for the job's state. The real test takes
  `StateMachineExample.jar` out of the image [VERIFY].
- **Airflow** `apache/airflow:3.3.2` (`MCLE_AIRFLOW_IMAGE`): `standalone`, simple auth manager with
  every user an admin, port 8080 [VERIFY], token from `GET /auth/token`, REST under `/api/v2`.
- **Trino** `trinodb/trino:484` (`MCLE_TRINO_IMAGE`), only with `MCLE_ATHENA_QUERIES=trino`: one
  Trino per caller (two at most), a Hive catalog on the Glue API and S3 of MCLE. The property
  names are from the current documentation and are [VERIFY] for 484, as is how far Trino's Glue
  client is served by MCLE's Glue. It is given a copy of the caller's own permissions, never
  more.
- Settings a container cannot honour are refused, not ignored.
- `tests/terraform/run.py` also tunnels plain HTTP, because the AWS provider calls MWAA on
  `api.<endpoint host>`.
- Dataproc and Cloud Composer were not built: no model for them is in `specs/specs.lock`.

## Sources

Under `raw.githubusercontent.com/`:

- Spark: `apache/spark-docker/master/3.5.5/`, `docker-library/official-images`
- Flink: `apache/flink-docker/master/1.20/scala_2.12-java17-ubuntu/` (`Dockerfile`,
  `docker-entrypoint.sh`), `apache/flink/release-1.20/docs/content/docs/deployment/resource-providers/standalone/docker.md`
- Runtime properties: `aws/aws-kinesisanalytics-runtime/master/src/main/`
- Airflow: `apache/airflow/3.3.2/` (`Dockerfile`, `scripts/docker/entrypoint_prod.sh`,
  `airflow-core/docs/core-concepts/auth-manager/simple/`)
- Trino: `trinodb/trino` (`core/docker/Dockerfile`, client protocol, Hive Glue metastore and S3
  file system documentation)
