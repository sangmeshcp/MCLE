# Email and SMS

MCLE captures the mail your code sends and **never delivers it**: there is no SMTP client, no
relay and no setting to forward messages. See
[RFC 0011](../../rfcs/0011-mail-engine.md) and [decision 0049](../decisions/0049-mail.md).

## The mailbox

```sh
curl "$AWS_ENDPOINT_URL/_mcle/mailbox?to=user@example.com"
mcle inspect mailbox
curl -X DELETE "$AWS_ENDPOINT_URL/_mcle/mailbox"
```

Filters: `channel` (`email`, `sms`), `cloud`, `service`, `from`, `to` (also searches cc and
bcc), `since` (RFC 3339) and `limit`. The sandbox header applies, and a reset clears the
mailbox. Each row has the addresses, subject, text, HTML, raw MIME (base64), headers, tags,
attachments and the outcome per recipient. The test libraries read it with `mailbox()`.

The mailbox holds real message content, such as reset links. Do not expose a `--bind` address
other than loopback to people who should not read it.

## Amazon SES

Both `ses` (v1) and `sesv2` clients work. Verify a sender first; it is verified at once.
Sending from anything else raises `MessageRejected`.

- Email and domain identities, `SendEmail`, `SendRawEmail`, templates (`{{name}}` and dotted
  paths) and, in v2, the suppression list and configuration sets.
- `bounce@`, `complaint@`, `success@` and `suppressionlist@simulator.amazonses.com` behave as
  in SES. A configuration set's SNS or EventBridge destination receives the events.
- IAM applies to the `ses:` actions on the identity, template and configuration set ARNs.

See [known gaps](../known-gaps.md) for what differs.
