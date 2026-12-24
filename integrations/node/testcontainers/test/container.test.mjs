// Needs Docker and MCLE_IMAGE built from this repository.
import { test } from 'node:test'
import { CreateQueueCommand, SQSClient } from '@aws-sdk/client-sqs'
import { startContainer } from 'mcle-testing-testcontainers'

const image = process.env.MCLE_IMAGE

test('runs in a container', { skip: !image && 'set MCLE_IMAGE to run', timeout: 180_000 }, async () => {
  const mcle = await startContainer(image)
  try {
    const sqs = new SQSClient({
      endpoint: mcle.client.url,
      region: mcle.client.region,
      credentials: { accessKeyId: 'test', secretAccessKey: 'test' }
    })
    await sqs.send(new CreateQueueCommand({ QueueName: 'in-a-container' }))
    await mcle.client.assertNoGaps('L2')
  } finally {
    await mcle.stop()
  }
})
