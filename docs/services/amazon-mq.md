# Amazon MQ

Brokers, ActiveMQ users, configurations and their revisions, tags, reboot, engine types and
instance options, for `aws mq`, boto3 and the Terraform resources `aws_mq_broker` and
`aws_mq_configuration`.

Without `--sidecars` a broker is a record. It reports `RUNNING`, and its endpoints resolve to
nothing.

## Real brokers

```sh
mcle start --sidecars docker
```

Each broker is then one container: `apache/activemq:5.19.13`, or `rabbitmq:4.2-management-alpine`
(`rabbitmq:3.13-management-alpine` for engine version 3.13). `CreateBroker` answers once the
broker does. `DescribeBroker` lists its endpoints on `127.0.0.1`, without TLS:

| Engine | Endpoints | Console |
|---|---|---|
| ActiveMQ | `tcp://`, `amqp://`, `stomp://`, `mqtt://`, `ws://` | ActiveMQ web console |
| RabbitMQ | `amqp://` | management UI and HTTP API |

- The users of the create request sign in to the broker. As on Amazon MQ, `CreateUser`,
  `UpdateUser` and `DeleteUser` on an ActiveMQ broker take effect at `RebootBroker`. A RabbitMQ
  broker has the one user it was created with; manage more through its management API.
- One container serves every deployment mode and instance type.
- Configurations are stored and versioned but not applied, so a broker whose configuration
  differs from the default is refused while containers are on.
- Override an image with `MCLE_SIDECAR_IMAGE_ACTIVEMQ` or `MCLE_SIDECAR_IMAGE_RABBITMQ`.
- The images are pulled by your container tool, not shipped with MCLE. MCLE's tests use a
  stand-in container tool: no broker image has been run with it.
