// Set MCLE_BIN to a built binary (or put mcle on PATH) to run these.
import assert from 'node:assert/strict'
import { after, before, describe, it } from 'node:test'
import { crc32 } from 'node:zlib'
import { CreateFunctionCommand, InvokeCommand, LambdaClient } from '@aws-sdk/client-lambda'
import { SendEmailCommand, SESClient, VerifyEmailIdentityCommand } from '@aws-sdk/client-ses'
import {
  CreateQueueCommand, ListQueuesCommand, ReceiveMessageCommand, SendMessageCommand
} from '@aws-sdk/client-sqs'
import { McleError, start } from 'mcle-testing'
import { aws, buckets, owned, sqs, storage, unemulated, unemulatedGcp } from './helpers.mjs'

const createQueue = async (client, name) =>
  (await client.send(new CreateQueueCommand({ QueueName: name }))).QueueUrl
const send = (client, QueueUrl, MessageBody, DelaySeconds) =>
  client.send(new SendMessageCommand({ QueueUrl, MessageBody, DelaySeconds }))
const receive = async (client, QueueUrl) =>
  (await client.send(new ReceiveMessageCommand({ QueueUrl }))).Messages ?? []
const queues = async (client) => (await client.send(new ListQueuesCommand({}))).QueueUrls ?? []

/** A zip archive holding one stored file. */
function zip (name, text) {
  const data = Buffer.from(text)
  const file = Buffer.from(name)
  const header = (signature, size, fields) => {
    const out = Buffer.alloc(size)
    out.writeUInt32LE(signature, 0)
    for (const [offset, value, bytes] of fields) out.writeUIntLE(value, offset, bytes)
    return out
  }
  const sizes = (at) => [[at, crc32(data), 4], [at + 4, data.length, 4], [at + 8, data.length, 4]]
  const local = Buffer.concat([
    header(0x04034b50, 30, [[4, 20, 2], ...sizes(14), [26, file.length, 2]]), file, data
  ])
  const central = Buffer.concat([
    header(0x02014b50, 46, [[4, 20, 2], [6, 20, 2], ...sizes(16), [28, file.length, 2]]), file
  ])
  const end = header(0x06054b50, 22,
    [[8, 1, 2], [10, 1, 2], [12, central.length, 4], [16, local.length, 4]])
  return Buffer.concat([local, central, end])
}

describe('mcle-testing', () => {
  let instance
  before(async () => { instance = await start(owned()) })
  after(() => instance.stop())

  const withSandbox = async (fn, from = instance) => {
    const mcle = await from.sandbox()
    try {
      return await fn(mcle)
    } finally {
      await mcle.close()
    }
  }
  const withInstance = async (options, fn) => {
    const own = await start(options)
    try {
      return await fn(own)
    } finally {
      await own.stop()
    }
  }

  it('reads messages and requests', () => withSandbox(async (mcle) => {
    const client = sqs(mcle)
    const url = await createQueue(client, 'jobs')
    await send(client, url, 'hello')
    const messages = await mcle.messages({ service: 'sqs', name: 'jobs' })
    assert.deepEqual(messages.map((m) => m.body), ['hello'])
    assert.equal((await receive(client, url)).length, 1, 'reading must not consume')
    assert.deepEqual((await mcle.requests({ op: 'SendMessage' })).map((r) => r.level), ['L2'])
    assert.deepEqual(await mcle.invocations(), [])
    assert.deepEqual(await mcle.mailbox(), [])
    await mcle.assertNoGaps('L2')
  }))

  it('reads invocations', () => withSandbox(async (mcle) => {
    const lambda = aws(LambdaClient, mcle)
    await lambda.send(new CreateFunctionCommand({
      FunctionName: 'echo',
      Runtime: 'python3.12',
      Role: 'arn:aws:iam::000000000000:role/r',
      Handler: 'h.handler',
      Code: { ZipFile: zip('h.py', 'def handler(event, context):\n    return event\n') }
    }))
    await lambda.send(new InvokeCommand({ FunctionName: 'echo', Payload: '{"n": 1}' }))
    const calls = await mcle.invocations({ name: 'echo' })
    assert.equal(calls.length, 1)
    assert.match(JSON.stringify(calls[0].result), /1/)
  }))

  it('reads the mailbox, which reset empties', () => withSandbox(async (mcle) => {
    const ses = aws(SESClient, mcle)
    await ses.send(new VerifyEmailIdentityCommand({ EmailAddress: 'app@example.com' }))
    await ses.send(new SendEmailCommand({
      Source: 'app@example.com',
      Destination: { ToAddresses: ['a@example.net'] },
      Message: { Subject: { Data: 'Reset' }, Body: { Text: { Data: 'link' } } }
    }))
    const mail = await mcle.mailbox()
    assert.deepEqual(mail.map((m) => m.subject), ['Reset'])
    await mcle.reset()
    assert.deepEqual(await mcle.mailbox(), [])
  }))

  it('works with the Google Cloud Storage SDK', () => withSandbox((mcle) =>
    withSandbox(async (other) => {
      await storage(mcle).createBucket('gcp-bucket')
      assert.deepEqual(await buckets(mcle), ['gcp-bucket'])
      assert.deepEqual(await buckets(other), [])
      assert.ok((await mcle.requests({ cloud: 'gcp' })).length >= 2)
      await mcle.assertNoGaps()
    })))

  it('isolates parallel sandboxes', async () => {
    const ids = await Promise.all([1, 2, 3, 4].map(() => withSandbox(async (mcle) => {
      const client = sqs(mcle)
      assert.deepEqual(await queues(client), [])
      await send(client, await createQueue(client, 'same'), mcle.id)
      assert.deepEqual((await mcle.messages()).map((m) => m.body), [mcle.id])
      return mcle.id
    })))
    assert.equal(new Set(ids).size, 4)
  })

  it('fails on a gap, which reset does not forget', () => withSandbox(async (mcle) => {
    const client = sqs(mcle)
    await createQueue(client, 'gone')
    await mcle.assertNoGaps('L2')
    await unemulated(mcle)
    await mcle.reset()
    assert.deepEqual(await queues(client), [])
    await assert.rejects(mcle.assertNoGaps('L1'),
      { name: 'AssertionError', message: /aws\/translate\/.*not implemented, 1 call\(s\)/ })
    await assert.rejects(mcle.gaps('L3'), RangeError)
  }))

  it('fails when it saw no calls', () => withSandbox(async (mcle) => {
    await assert.rejects(mcle.assertNoGaps(), /recorded no calls/)
    await mcle.assertNoGaps('L2', { allowNoCalls: true })
  }))

  // Its own instance: other tests must not see these calls.
  it('judges default sandbox calls from the sandbox on', () => withInstance(owned(), async (own) => {
    await unemulatedGcp(own.client)
    await withSandbox(async (mcle) => {
      assert.deepEqual(await mcle.gaps(), [])
      await unemulatedGcp(own.client)
      assert.deepEqual((await mcle.gaps()).map((g) => [g.cloud, g.calls]), [['gcp', 1]])
    }, own)
  }))

  it('removes fault rules with the sandbox', () => withInstance(owned(), async (own) => {
    await withSandbox(async (mcle) => {
      const client = sqs(mcle)
      await mcle.faults({ service: 'sqs', error: { code: 'Boom', status: 400 } })
      await assert.rejects(queues(client), /Boom/)
      // An injected error is not a gap.
      assert.deepEqual(await mcle.gaps(), [])
      await mcle.clearFaults()
      await queues(client)
      await mcle.faults({ service: 'sqs', error: { code: 'Boom', status: 400 } })
    }, own)
    assert.deepEqual(await own.client.faults(), [])
  }))

  it('advances a fixed clock', () =>
    withInstance(owned(['--clock', 'fixed:2030-01-01T00:00:00Z']), async (own) => {
      const client = sqs(own.client)
      const url = await createQueue(client, 'later')
      await send(client, url, 'x', 900)
      assert.equal((await receive(client, url)).length, 0)
      await own.client.advanceClock(16 * 60_000)
      assert.equal((await receive(client, url)).length, 1)
    }))

  it('refuses to advance the real clock', () => withInstance(owned(['--clock', 'real']), (own) =>
    assert.rejects(own.client.advanceClock(3_600_000), /did not move/)))

  it('names the sandbox in env and applyEnv restores', () => withSandbox(async (mcle) => {
    const env = await mcle.env()
    assert.equal(env.AWS_ACCESS_KEY_ID, mcle.accessKey)
    assert.notEqual(mcle.accessKey, 'test')
    assert.match(env.MCLE_KAFKA_BOOTSTRAP, /^127\.0\.0\.1:/)
    assert.deepEqual(mcle.headers, { 'x-mcle-sandbox': mcle.id })
    await assert.rejects(mcle.sandbox(), McleError)
    process.env.AWS_ENDPOINT_URL_SQS = 'http://elsewhere.invalid'
    const restore = await mcle.applyEnv()
    assert.equal(process.env.AWS_ENDPOINT_URL_SQS, undefined)
    assert.equal(process.env.AWS_ACCESS_KEY_ID, mcle.accessKey)
    restore()
    assert.equal(process.env.AWS_ENDPOINT_URL_SQS, 'http://elsewhere.invalid')
    delete process.env.AWS_ENDPOINT_URL_SQS
  }))

  it('shares a running instance', async () => {
    const warnings = []
    const options = { ...owned(), endpoint: instance.url, onWarning: (w) => warnings.push(w) }
    await withInstance(options, async (shared) => {
      assert.equal(shared.client.owned, false)
      await withSandbox(async (mcle) => {
        await createQueue(sqs(mcle), 'mine')
        await unemulatedGcp(shared.client)
        await mcle.assertNoGaps()
        assert.equal(warnings.length, 1)
        assert.match(warnings[0], /shared default sandbox/)
      }, shared)
    })
    // Stopping a shared instance leaves the server running.
    await instance.client.env()
  })

  it('attaches to MCLE_ENDPOINT', () =>
    withInstance({ env: { MCLE_ENDPOINT: `${instance.url}/` } }, async (shared) => {
      assert.deepEqual([shared.client.owned, shared.url], [false, instance.url])
    }))

  it('explains start failures', async () => {
    await assert.rejects(start(owned(['--iam', 'bogus'])), /bad --iam/)
    await assert.rejects(start({ ...owned(), binary: '/nonexistent/mcle' }), /nonexistent/)
    await assert.rejects(start({ env: {} }), /no mcle binary/)
  })
})
