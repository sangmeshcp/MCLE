// Type check only: the declarations as an ES module sees them.
import { after, afterEach, before, beforeEach } from 'node:test'
import { start, useMcle, type Fault, type Gap, type Level, type Message } from 'mcle-testing'

export async function use (): Promise<Message[]> {
  const instance = await start({ args: ['--iam', 'enforce'] })
  const sandbox = await instance.sandbox()
  const level: Level = 'L2'
  const gaps: Gap[] = await sandbox.gaps(level)
  const fault: Fault = { service: 'sqs', times: gaps.length }
  await sandbox.faults(fault)
  const mcle = useMcle({ before, after, beforeEach, afterEach })
  return await mcle.sandbox.messages({ name: 'jobs' })
}
