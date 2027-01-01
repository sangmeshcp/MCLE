# Audit, compliance and resource management

## CloudTrail

Trails and event data stores are control-plane resources: MCLE keeps them, checks what they refer
to and reports them back. It records and delivers no events.

- Trails: create, read, update and delete, with the account's limit of 5 per region. The S3
  bucket, and any SNS topic, CloudWatch log group, IAM role and KMS key a trail names, must
  exist. The bucket policy is not checked.
- A multi-region trail is seen from every region and changed only from its home region.
- Basic and advanced event selectors and Insights selectors are validated and stored.
  `StartLogging` and `StopLogging` set the status `GetTrailStatus` reports; it never reports a
  delivery.
- Event data stores: create, update, delete with termination protection, restore within 7 days,
  start and stop ingestion. They hold no events, and queries are not implemented.
- `LookupEvents` is not implemented. Use `GET /_mcle/requests` to see the calls MCLE has handled.
