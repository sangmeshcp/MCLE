import { DEFAULT_SANDBOX, call, McleError, type Sandbox } from './client.js'
import { start, type McleInstance, type StartOptions } from './instance.js'

type Hook = (fn: () => Promise<void>) => unknown

/** The hooks of Jest or Vitest (`beforeAll`, `afterAll`) or of `node:test` (`before`, `after`). */
export interface Hooks {
  beforeAll?: Hook
  afterAll?: Hook
  before?: Hook
  after?: Hook
  beforeEach: Hook
  afterEach: Hook
}

export interface UseOptions extends StartOptions {
  /**
   * Set the client variables in `process.env` for each test and restore them after it (the
   * default). Turn off for concurrent tests.
   */
  setEnv?: boolean
  /**
   * Do not reset the default sandbox before each test, so that what a `beforeAll` created
   * there stays. Needed too when tests run concurrently.
   */
  keepDefaultState?: boolean
}

/**
 * One instance for the surrounding tests and a new sandbox for each:
 *
 * ```js
 * const mcle = useMcle({ beforeAll, afterAll, beforeEach, afterEach })
 * test('...', async () => { await mcle.sandbox.assertNoGaps('L2') })
 * ```
 */
export function useMcle (hooks: Hooks, options: UseOptions = {}): {
  readonly instance: McleInstance
  readonly sandbox: Sandbox
} {
  const beforeAll = hooks.beforeAll ?? hooks.before
  const afterAll = hooks.afterAll ?? hooks.after
  if (beforeAll === undefined || afterAll === undefined) {
    throw new McleError('useMcle needs beforeAll and afterAll (node:test: before and after)')
  }
  const setEnv = options.setEnv ?? true
  let instance: McleInstance | undefined
  let sandbox: Sandbox | undefined
  let restoreInstance: (() => void) | undefined
  let restoreSandbox: (() => void) | undefined

  beforeAll(async () => {
    instance = await start(options)
    if (setEnv) restoreInstance = await instance.client.applyEnv()
  })
  hooks.beforeEach(async () => {
    const current = running(instance, 'instance')
    if (current.client.owned && !options.keepDefaultState) {
      // Clients of clouds other than AWS land in the default sandbox.
      await call(current.url, 'POST', 'reset', DEFAULT_SANDBOX)
    }
    sandbox = await current.sandbox()
    if (setEnv) restoreSandbox = await sandbox.applyEnv()
  })
  hooks.afterEach(async () => {
    restoreSandbox?.()
    restoreSandbox = undefined
    const done = sandbox
    sandbox = undefined
    await done?.close()
  })
  afterAll(async () => {
    restoreInstance?.()
    await instance?.stop()
    instance = undefined
  })

  function running<T> (value: T | undefined, what: string): T {
    if (value === undefined) throw new McleError(`no ${what}: use it inside a test`)
    return value
  }

  return {
    get instance () { return running(instance, 'instance') },
    get sandbox () { return running(sandbox, 'sandbox') }
  }
}
