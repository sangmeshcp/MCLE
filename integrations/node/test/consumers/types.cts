// Type check only: the declarations as a CommonJS module sees them.
import mcle = require('mcle-testing')

export async function use (): Promise<mcle.Request[]> {
  const instance: mcle.McleInstance = await mcle.start()
  return await instance.client.requests({ service: 'sqs', limit: 1 })
}
