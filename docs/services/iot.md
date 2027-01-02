# IoT Core

MCLE serves the IoT Core registry (things, types, groups, billing groups), certificates and
policies, topic rules, jobs, the data endpoint, and the HTTPS data plane (device shadows,
Publish and retained messages).

It also serves role aliases, job templates, fleet indexing (`SearchIndex`) and dynamic thing
groups.

## No MQTT broker

Devices cannot connect over MQTT: there is no broker, and no IoT Jobs data plane. Publish and
shadow updates go over HTTPS (the `iot-data` SDK clients). Certificates are issued by the emulator
and authenticate nothing, IoT policies are stored but not enforced, and a job execution stays
`QUEUED` until it is canceled.

## Fleet indexing and dynamic groups

`SearchIndex` works once `UpdateIndexingConfiguration` turns indexing on. Queries name their
fields (`thingName:sensor-*`, `attributes.floor>2`, `attributes.floor:[1 TO 3]`,
`thingTypeName:x AND NOT thingGroupNames:retired`). Only the registry is indexed, so
`REGISTRY_AND_SHADOW` and connectivity indexing are refused. A dynamic thing group's members are
the things its query matches now.

## Topic rules

A published message reaches every enabled rule whose `FROM` topic filter matches. Rules deliver to
SQS, SNS, Lambda, Kinesis, Firehose, S3 and other topics (`republish`), with `${…}` substitutions
and the rule's `errorAction` when a delivery fails. Deliveries run as the action's role (Lambda as
`iot.amazonaws.com`), so with IAM enforcement on they need the same permissions as in AWS.

The SQL supported is `SELECT` (with `AS`), `FROM`, `WHERE`, arithmetic and comparisons, and the
functions `topic`, `timestamp`, `clientid`, `accountid`, `newuuid`, `concat`, `lower`, `upper`,
`length`, `substring`, `indexof`, `startswith`, `endswith`, `abs`, `floor`, `ceil`, `round`,
`isNull` and `isUndefined`. Anything else is refused with `SqlParseException` when the rule is
created.

```python
iot = boto3.client("iot", endpoint_url="http://localhost:4700")
iot.create_topic_rule(ruleName="hot", topicRulePayload={
    "sql": "SELECT temperature, topic(2) AS device FROM 'sensors/+' WHERE temperature > 20",
    "actions": [{"sqs": {"roleArn": role, "queueUrl": queue_url}}]})
boto3.client("iot-data", endpoint_url="http://localhost:4700").publish(
    topic="sensors/d1", payload=b'{"temperature": 25}')
```

## CA certificates

`GetRegistrationCode`, `RegisterCACertificate` and the other CA operations parse and verify real
X.509: in `DEFAULT` mode the verification certificate must be signed by the CA and carry the
registration code as its common name. `RegisterCertificate` accepts only a certificate that a
registered CA signed; use `RegisterCertificateWithoutCA` for any other. No device connects, so
auto-registration is recorded and never happens.
