import { request as httpRequest, Agent as HttpAgent } from 'node:http'
import { request as httpsRequest, Agent as HttpsAgent } from 'node:https'

export const DEFAULT_SANDBOX = 'default'
export const SANDBOX_HEADER = 'x-mcle-sandbox'

// Agents of our own, so that management calls never go through a proxy from the environment.
const httpAgent = new HttpAgent()
const httpsAgent = new HttpsAgent()

// Ambient settings that would send a client somewhere else or with other credentials.
const CONFLICTING = [
  'AWS_PROFILE',
  'AWS_DEFAULT_PROFILE',
  'AWS_SESSION_TOKEN',
  'AWS_SECURITY_TOKEN',
  'AWS_IGNORE_CONFIGURED_ENDPOINT_URLS'
]

export class McleError extends Error {
  override name = 'McleError'
}

/** `L1`: every operation exists. `L2`: data operations also behave, not only store. */
export type Level = 'L1' | 'L2'

export interface Filter {
  cloud?: string
  service?: string
  /** The queue, stream or function (messages and invocations). */
  name?: string
  /** The operation (requests). */
  op?: string
  limit?: number
  /** Other query parameters of the endpoint, such as `outcome` or `request_id`. */
  [parameter: string]: string | number | undefined
}

export interface Message {
  cloud: string
  service: string
  kind: string
  name: string
  id: string
  body: string
  body_encoding: 'utf-8' | 'base64'
  attributes: Record<string, unknown>
  state?: string
  [field: string]: unknown
}

export interface Invocation {
  name: string
  function: string
  request_id: string
  payload: unknown
  result: unknown
  error: unknown
  logs: unknown
  [field: string]: unknown
}

export interface Request {
  time: string
  request_id: string
  cloud: string
  service: string
  op: string
  level: string
  status: number
  outcome: string
  resource: string
  [field: string]: unknown
}

/** A fault rule, as in `--faults`. Unset selectors match everything. */
export interface Fault {
  cloud?: string
  service?: string
  op?: string
  resource?: string
  principal?: string
  error?: { code: string, status?: number, message?: string }
  latency_ms?: number
  times?: number
}

export class Gap {
  constructor (
    readonly cloud: string,
    readonly service: string,
    readonly op: string,
    readonly level: string,
    readonly status: number,
    readonly calls: number
  ) {}

  toString (): string {
    const why = this.level === 'L0' ? 'not implemented' : 'stored only (L1)'
    return `${this.cloud}/${this.service}/${this.op}: ${why}, ${this.calls} call(s)`
  }
}

export interface Entry {
  request_id: string
  cloud: string
  service: string
  op: string
  level: string
  plane: string
  status: number
}

export function isGap (entry: Pick<Entry, 'level' | 'plane'>, level: Level): boolean {
  // MCLE records unknown services and refused options as L0.
  return entry.level === 'L0' || (level === 'L2' && entry.level === 'L1' && entry.plane === 'Data')
}

function group (entries: Entry[], level: Level): Gap[] {
  const counts = new Map<string, { entry: Entry, calls: number }>()
  for (const entry of entries) {
    if (!isGap(entry, level)) continue
    const key = JSON.stringify([entry.cloud, entry.service, entry.op, entry.level, entry.status])
    const found = counts.get(key)
    if (found) found.calls++
    else counts.set(key, { entry, calls: 1 })
  }
  return [...counts.entries()]
    .sort(([a], [b]) => a < b ? -1 : 1)
    .map(([, { entry: e, calls }]) => new Gap(e.cloud, e.service, e.op, e.level, e.status, calls))
}

export interface ClientOptions {
  /**
   * Only this test run sends the instance requests, so the assertions judge every call rather
   * than one sandbox.
   */
  owned?: boolean
  caPath?: string
  /** Addresses of the Kafka, AMQP, registry and DNS listeners. */
  wire?: Record<string, string>
  onWarning?: (message: string) => void
}

/** Sends one management call and returns the parsed body. */
export function call<T> (
  url: string, method: string, path: string, sandbox?: string, body?: unknown, timeout = 30_000
): Promise<T> {
  const what = `${method} /_mcle/${path}`
  return new Promise<T>((resolve, reject) => {
    const fail = (why: string): void => reject(new McleError(`${what}: ${why}`))
    try {
      const target = new URL(`${url}/_mcle/${path}`)
      const secure = target.protocol === 'https:'
      const data = body === undefined ? undefined : JSON.stringify(body)
      const headers: Record<string, string | number> = { 'content-type': 'application/json' }
      if (data !== undefined) headers['content-length'] = Buffer.byteLength(data)
      if (sandbox !== undefined) headers[SANDBOX_HEADER] = sandbox
      const req = (secure ? httpsRequest : httpRequest)(
        target, { method, headers, agent: secure ? httpsAgent : httpAgent, timeout },
        (res) => {
          const chunks: Buffer[] = []
          res.on('data', (chunk: Buffer) => chunks.push(chunk))
          res.on('error', (e) => fail(e.message))
          res.on('end', () => {
            const text = Buffer.concat(chunks).toString('utf8')
            const status = res.statusCode ?? 0
            if (status >= 300) return fail(`HTTP ${status}: ${text.trim()}`)
            try {
              resolve((text ? JSON.parse(text) : null) as T)
            } catch (e) {
              fail((e as Error).message)
            }
          })
        })
      req.on('timeout', () => req.destroy(new Error('timed out')))
      req.on('error', (e) => fail(e.message))
      req.end(data)
    } catch (e) {
      fail((e as Error).message)
    }
  })
}

/**
 * Client for the management API (`/_mcle`) of one instance.
 *
 * On an instance this run started every call it records is read and judged; on a shared one
 * only the default sandbox (or, for a {@link Sandbox}, that sandbox). Fault rules and the clock
 * belong to the whole instance.
 */
export class Client {
  readonly url: string
  readonly owned: boolean
  readonly caPath: string | undefined
  /** MCLE accepts any secret. */
  readonly secretAccessKey = 'test'
  readonly region = 'us-east-1'
  protected readonly wire: Record<string, string>
  protected readonly warn: (message: string) => void
  /** Sandboxes read and judged; undefined is the whole instance. */
  protected scopes: Array<string | undefined>
  protected baseline = new Set<string>()
  private readonly seen = new Map<string, Entry>()
  private faultsBefore: Fault[] | undefined

  constructor (url: string, options: ClientOptions = {}) {
    while (url.endsWith('/')) url = url.slice(0, -1)
    this.url = url
    this.owned = options.owned ?? false
    this.caPath = options.caPath
    this.wire = options.wire ?? {}
    this.warn = options.onWarning ?? ((message) => console.warn(`mcle: warning: ${message}`))
    this.scopes = [this.owned ? undefined : DEFAULT_SANDBOX]
  }

  /** The AWS access key that routes to this client's sandbox. */
  get accessKey (): string {
    return 'test'
  }

  /** Headers that route a request of any cloud to this client's sandbox. */
  get headers (): Record<string, string> {
    return {}
  }

  protected call<T> (method: string, path: string, sandbox?: string, body?: unknown): Promise<T> {
    return call<T>(this.url, method, path, sandbox, body)
  }

  /** The variables of `mcle env`, with the addresses of the wire protocol listeners. */
  async env (): Promise<Record<string, string>> {
    return { ...await this.call<Record<string, string>>('GET', 'env'), ...this.wire }
  }

  /**
   * Sets the client variables in `process.env` and removes settings that would override them.
   * Returns a function that restores them. The environment is shared by every test in the
   * process, so do not use this while tests run concurrently.
   */
  async applyEnv (): Promise<() => void> {
    const env = await this.env()
    const before = new Map<string, string | undefined>()
    const set = (name: string, value: string | undefined): void => {
      if (!before.has(name)) before.set(name, process.env[name])
      if (value === undefined) delete process.env[name]
      else process.env[name] = value
    }
    for (const name of Object.keys(process.env)) {
      if (CONFLICTING.includes(name) || name.startsWith('AWS_ENDPOINT_URL_')) set(name, undefined)
    }
    for (const [name, value] of Object.entries(env)) set(name, value)
    const host = new URL(this.url).hostname
    for (const name of ['NO_PROXY', 'no_proxy']) {
      const hosts = (process.env[name] ?? '').split(',').filter(Boolean)
      set(name, [...new Set([...hosts, 'localhost', '127.0.0.1', host])].join(','))
    }
    return () => {
      for (const [name, value] of before) {
        if (value === undefined) delete process.env[name]
        else process.env[name] = value
      }
      before.clear()
    }
  }

  private async rows<T> (path: string, filter: Filter = {}): Promise<T[]> {
    const query = new URLSearchParams()
    for (const [name, value] of Object.entries(filter)) {
      if (value !== undefined) query.set(name, String(value))
    }
    const suffix = query.toString() ? `?${query.toString()}` : ''
    const all: T[] = []
    for (const scope of this.scopes) all.push(...await this.call<T[]>('GET', path + suffix, scope))
    return all
  }

  /** Queue and stream contents, read without consuming them. */
  messages (filter?: Filter): Promise<Message[]> {
    return this.rows<Message>('messages', filter)
  }

  /** Function calls with payload, result, error and logs. */
  invocations (filter?: Filter): Promise<Invocation[]> {
    return this.rows<Invocation>('invocations', filter)
  }

  /** Email and SMS the emulator captured and did not send, oldest first. */
  mailbox (): Promise<Array<Record<string, unknown>>> {
    return this.rows<Record<string, unknown>>('mailbox')
  }

  /** Recent API calls, oldest first. */
  async requests (filter?: Filter): Promise<Request[]> {
    const all = await this.rows<Request>('requests', filter)
    return all.sort((a, b) => a.time < b.time ? -1 : a.time > b.time ? 1 : 0)
  }

  /** Deletes resources and recorded calls. Calls made so far are still judged. */
  async reset (): Promise<void> {
    await this.collect()
    for (const scope of this.scopes) await this.call('POST', 'reset', scope)
    this.baseline.clear()
  }

  /**
   * Moves the emulator's clock forward, for the whole instance and for good. The instance
   * needs `--clock fixed:<RFC 3339 time>` or `MCLE_CLOCK`.
   */
  async advanceClock (milliseconds: number): Promise<void> {
    const advance = async (ms: number): Promise<number> =>
      (await this.call<{ now: number }>('POST', 'clock/advance', undefined, { ms })).now
    const before = await advance(0)
    const moved = await advance(Math.round(milliseconds)) - before
    // The real clock ignores the request without saying so. Times are whole seconds, so very
    // short advances cannot be checked.
    if (milliseconds >= 2000 && moved < Math.floor(milliseconds / 1000) - 1) {
      throw new McleError('the clock did not move: start the instance with --clock ' +
        'fixed:<RFC 3339 time> (or MCLE_CLOCK)')
    }
  }

  private async rememberFaults (): Promise<void> {
    this.faultsBefore ??= await this.call<Fault[]>('GET', 'faults')
  }

  /**
   * Adds fault rules and returns all rules. Rules apply to the whole instance and are removed
   * again when this client is closed.
   */
  async faults (...rules: Fault[]): Promise<Fault[]> {
    if (rules.length > 0) {
      await this.rememberFaults()
      await this.call('POST', 'faults', undefined, rules)
    }
    return await this.call<Fault[]>('GET', 'faults')
  }

  /** Removes all rules until this client is closed. */
  async clearFaults (): Promise<void> {
    await this.rememberFaults()
    await this.call('DELETE', 'faults')
  }

  protected async restoreFaults (): Promise<void> {
    if (this.faultsBefore !== undefined) {
      await this.call('PUT', 'faults', undefined, this.faultsBefore)
      this.faultsBefore = undefined
    }
  }

  protected async entries (scope: string | undefined): Promise<Entry[]> {
    return (await this.call<{ entries: Entry[] }>('GET', 'report?format=json', scope)).entries
  }

  private async collect (): Promise<void> {
    for (const scope of this.scopes) {
      for (const entry of await this.entries(scope)) {
        if (!this.baseline.has(entry.request_id)) this.seen.set(entry.request_id, entry)
      }
    }
  }

  /** Judged calls that were not emulated at `level`. */
  async gaps (level: Level = 'L2'): Promise<Gap[]> {
    if (level !== 'L1' && level !== 'L2') {
      throw new RangeError(`level must be L1 or L2, not ${String(level)}`)
    }
    await this.collect()
    return group([...this.seen.values()], level)
  }

  protected strayGaps (entries: Entry[], level: Level): Gap[] {
    return group(entries, level)
  }

  /**
   * Fails, naming the operations, if a judged call was not emulated at `level`. Fails too when
   * no call was recorded, which usually means the code under test is not talking to this
   * instance or sandbox.
   */
  async assertNoGaps (level: Level = 'L2', options: { allowNoCalls?: boolean } = {}): Promise<void> {
    const found = await this.gaps(level)
    if (found.length > 0) {
      throw new AssertionError(`MCLE did not emulate ${found.length} operation(s) at ${level}:\n` +
        found.map((gap) => `  ${gap.toString()}`).join('\n'))
    }
    if (this.seen.size === 0 && !options.allowNoCalls) {
      throw new AssertionError('MCLE recorded no calls here, so there is nothing to judge. ' +
        'Check that the code under test uses this instance (and, for a sandbox, its access ' +
        `key or the ${SANDBOX_HEADER} header), or pass { allowNoCalls: true }.`)
    }
  }

  /** A new isolated sandbox; close it when done. */
  async sandbox (): Promise<Sandbox> {
    const made = await this.call<Made>('POST', 'sandboxes', undefined, {})
    const before = await this.entries(DEFAULT_SANDBOX)
    return new Sandbox(this.url, this.options(), made, before)
  }

  private options (): ClientOptions {
    return { owned: this.owned, caPath: this.caPath, wire: this.wire, onWarning: this.warn }
  }

  /** Removes the fault rules this client added. Stopping an instance is separate. */
  async close (): Promise<void> {
    await this.restoreFaults()
  }
}

class AssertionError extends Error {
  override name = 'AssertionError'
}

interface Made {
  id: string
  access_key: string
  env: Record<string, string>
}

/**
 * One sandbox of an instance, deleted when closed.
 *
 * AWS clients using `accessKey` land in it. Other clouds' clients must send `headers`; on an
 * instance this run owns, their calls in the default sandbox made after this sandbox was
 * created are read and judged as well, which includes the calls of tests running at the same
 * time.
 */
export class Sandbox extends Client {
  readonly id: string
  private readonly made: Made
  private readonly defaultBefore: Set<string>
  private closed = false

  /** Use {@link Client.sandbox}. */
  constructor (url: string, options: ClientOptions, made: Made, defaultEntries: Entry[]) {
    super(url, options)
    this.made = made
    this.id = made.id
    this.defaultBefore = new Set(defaultEntries.map((e) => e.request_id))
    this.scopes = [made.id]
    if (this.owned) {
      this.scopes.push(DEFAULT_SANDBOX)
      this.baseline = new Set(this.defaultBefore)
    }
  }

  override get accessKey (): string {
    return this.made.access_key
  }

  override get headers (): Record<string, string> {
    return { [SANDBOX_HEADER]: this.id }
  }

  override async env (): Promise<Record<string, string>> {
    return { ...this.made.env, ...this.wire }
  }

  override async assertNoGaps (level: Level = 'L2', options: { allowNoCalls?: boolean } = {}): Promise<void> {
    if (!this.owned) {
      const fresh = (await this.entries(DEFAULT_SANDBOX))
        .filter((e) => !this.defaultBefore.has(e.request_id))
      const stray = this.strayGaps(fresh, level)
      if (stray.length > 0) {
        this.warn('gaps in the shared default sandbox, which may or may not be this test\'s: ' +
          stray.join('; '))
      }
    }
    await super.assertNoGaps(level, options)
  }

  override async sandbox (): Promise<Sandbox> {
    throw new McleError('sandboxes do not nest; call sandbox() on the instance client')
  }

  override async close (): Promise<void> {
    if (this.closed) return
    this.closed = true
    await this.restoreFaults()
    await this.call('DELETE', `sandboxes/${this.id}`)
  }
}
