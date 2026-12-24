import assert from 'node:assert/strict'
import { start } from 'mcle-testing'

const instance = await start()
await instance.client.assertNoGaps('L2', { allowNoCalls: true })
assert.match(import.meta.resolve('mcle-testing'), /dist\/esm\/index\.js$/)
await instance.stop()
