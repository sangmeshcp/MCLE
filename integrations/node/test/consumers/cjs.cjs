const assert = require('node:assert/strict')
const { start } = require('mcle-testing')

async function main () {
  const instance = await start()
  await instance.client.assertNoGaps('L2', { allowNoCalls: true })
  assert.match(require.resolve('mcle-testing'), /dist\/cjs\/index\.js$/)
  await instance.stop()
}

main()
