/* global beforeAll, afterAll, beforeEach, afterEach, describe, test, expect */
const { useMcle } = require('mcle-testing')

describe('Jest', () => {
  const mcle = useMcle({ beforeAll, afterAll, beforeEach, afterEach })

  test('gets a sandbox with the client variables', async () => {
    expect(process.env.AWS_ACCESS_KEY_ID).toBe(mcle.sandbox.accessKey)
    await expect(mcle.sandbox.assertNoGaps()).rejects.toThrow('recorded no calls')
    await mcle.sandbox.assertNoGaps('L2', { allowNoCalls: true })
  })

  test('starts and stops beside the shared one', async () => {
    const { start } = require('mcle-testing')
    const own = await start()
    expect(own.url).not.toBe(mcle.instance.url)
    await own.stop()
  })
})
