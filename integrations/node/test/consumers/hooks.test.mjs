import { CreateQueueCommand, ListQueuesCommand, SQSClient } from '@aws-sdk/client-sqs'
import { useMcle } from 'mcle-testing'
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } from 'vitest'

describe('Vitest', () => {
  const mcle = useMcle({ beforeAll, afterAll, beforeEach, afterEach })
  const seen = new Set()

  for (const turn of [1, 2]) {
    test(`test ${turn} starts empty`, async () => {
      seen.add(mcle.sandbox.id)
      // The SDK reads the endpoint and keys that the hooks put in the environment.
      const sqs = new SQSClient({})
      expect((await sqs.send(new ListQueuesCommand({}))).QueueUrls ?? []).toEqual([])
      await sqs.send(new CreateQueueCommand({ QueueName: 'same' }))
      await mcle.sandbox.assertNoGaps('L2')
      expect(seen.size).toBe(turn)
    })
  }
})
