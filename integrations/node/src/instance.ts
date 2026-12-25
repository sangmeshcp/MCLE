import { spawn, type ChildProcess } from 'node:child_process'
import { accessSync, constants, mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { delimiter, join, resolve } from 'node:path'
import { call, Client, McleError, type Sandbox } from './client.js'

/*
 * Runs mcle under a shell that watches its standard input, a pipe from this process. The pipe
 * closes on stop() and when this process dies, however it dies (which exit and signal handlers
 * cannot promise, least of all inside Jest); the shell then stops mcle and removes the
 * temporary directory.
 */
const WATCHDOG = `log=$1 dir=$2
shift 2
"$@" >"$log" 2>&1 </dev/null &
pid=$!
trap 'kill "$pid"' INT TERM HUP
exec 3<&0
{
  cat <&3
  # mcle has already gone when it failed to start: leave its log for the caller to read.
  kill "$pid" || sleep 5
  n=0
  while kill -0 "$pid"; do
    n=$((n + 1))
    [ "$n" -lt 100 ] || kill -9 "$pid"
    sleep 0.1
  done
  rm -rf -- "$dir"
} >/dev/null 2>&1 &
exec 3<&-
wait "$pid"
status=$?
while kill -0 "$pid" 2>/dev/null; do
  wait "$pid"
  status=$?
done
exit "$status"
`

export interface StartOptions {
  /** The mcle binary, overriding `MCLE_BIN`, the `mcle` npm package and `PATH`. */
  binary?: string
  /** A running server to share, overriding `MCLE_ENDPOINT`. */
  endpoint?: string
  /** Extra `mcle start` flags, such as `['--iam', 'enforce']`. */
  args?: string[]
  /** The environment to read settings from and to give the process. */
  env?: Record<string, string | undefined>
  /** Where warnings go; `console.warn` by default. */
  onWarning?: (message: string) => void
}

const NPM_PLATFORMS: Record<string, string> = {
  'linux-x64': 'mcle-linux-x64',
  'linux-arm64': 'mcle-linux-arm64',
  'darwin-x64': 'mcle-darwin',
  'darwin-arm64': 'mcle-darwin'
}

/** The binary of the `mcle` npm package, if the project under test has it installed. */
function fromNpmPackage (): string | undefined {
  const platform = NPM_PLATFORMS[`${process.platform}-${process.arch}`]
  if (platform === undefined) return undefined
  try {
    const launcher = createRequire(join(process.cwd(), 'noop.js')).resolve('mcle/package.json')
    return createRequire(launcher).resolve(`${platform}/bin/mcle`)
  } catch {
    return undefined
  }
}

function executable (path: string): boolean {
  try {
    accessSync(path, constants.X_OK)
    return statSync(path).isFile()
  } catch {
    return false
  }
}

export function findBinary (options: StartOptions = {}): string {
  const env = options.env ?? process.env
  const found = options.binary || env['MCLE_BIN'] || fromNpmPackage() ||
    (env['PATH'] ?? '').split(delimiter).map((dir) => resolve(dir || '.', 'mcle')).find(executable)
  if (!found) {
    throw new McleError('no mcle binary: set MCLE_BIN, install the mcle package, put mcle on ' +
      'PATH, or set MCLE_ENDPOINT')
  }
  // A bare name is looked up on PATH by the shell.
  if (found.includes('/') && !executable(found)) {
    throw new McleError(`cannot run mcle: ${found} is not an executable file`)
  }
  return found
}

/** One MCLE server: a process this one runs, or a shared one. */
export class McleInstance {
  private stopping: Promise<void> | undefined

  /** Use {@link start}. */
  constructor (
    /** A client of the whole instance, or of a shared one's default sandbox. */
    readonly client: Client,
    private readonly child?: ChildProcess,
    private readonly directory?: string
  ) {}

  get url (): string {
    return this.client.url
  }

  /** A new isolated sandbox; close it when done. */
  sandbox (): Promise<Sandbox> {
    return this.client.sandbox()
  }

  /** Stops a server this instance started. A shared one keeps running. */
  stop (): Promise<void> {
    this.stopping ??= (async () => {
      try {
        await this.client.close()
      } finally {
        await stopProcess(this.child, this.directory)
      }
    })()
    return this.stopping
  }
}

async function stopProcess (child?: ChildProcess, directory?: string): Promise<void> {
  if (child !== undefined && child.exitCode === null && child.signalCode === null) {
    await new Promise<void>((done) => {
      const timer = setTimeout(() => child.kill(), 15_000)
      child.once('exit', () => {
        clearTimeout(timer)
        done()
      })
      child.ref()
      child.stdin?.end()
    })
  }
  child?.stdin?.destroy()
  if (directory !== undefined) rmSync(directory, { recursive: true, force: true, maxRetries: 3 })
}

/**
 * Attaches to `MCLE_ENDPOINT` if set, and otherwise runs `mcle start` on free ports. The
 * process is stopped by `stop()`, and also when this process ends in any way. Linux and macOS
 * only.
 */
export async function start (options: StartOptions = {}): Promise<McleInstance> {
  const env = options.env ?? process.env
  const onWarning = options.onWarning
  const endpoint = options.endpoint || env['MCLE_ENDPOINT']
  if (endpoint) return new McleInstance(await connect(endpoint, { onWarning }))
  if (process.platform === 'win32') {
    throw new McleError('mcle runs on Linux and macOS; set MCLE_ENDPOINT')
  }
  const binary = findBinary(options)
  const directory = mkdtempSync(join(tmpdir(), 'mcle-test-'))
  const portFile = join(directory, 'ports.json')
  const log = join(directory, 'mcle.log')
  // A private CA, so parallel instances do not race to create the shared one.
  const caDir = env['MCLE_CA_DIR'] || join(directory, 'ca')
  const args = ['start', '--port', '0', '--port-file', portFile, '--ca-dir', caDir]
  for (const wire of ['kafka', 'amqp', 'registry', 'dns']) args.push(`--${wire}-port`, '0')
  const child = spawn('/bin/sh',
    ['-c', WATCHDOG, 'mcle-watchdog', log, directory, binary, ...args, ...options.args ?? []],
    { stdio: ['pipe', 'ignore', 'ignore'], env: env as NodeJS.ProcessEnv })
  let spawnError: Error | undefined
  child.on('error', (e) => { spawnError = e })
  child.stdin?.on('error', () => {})
  try {
    const deadline = Date.now() + 30_000
    for (;;) {
      const client = await ready(portFile, join(caDir, 'ca.pem'), onWarning)
      if (client !== undefined) {
        // A test run that forgets stop() still ends; the closing pipe then stops mcle.
        child.unref()
        ;(child.stdin as unknown as { unref?: () => void })?.unref?.()
        return new McleInstance(client, child, directory)
      }
      const why = spawnError !== undefined
        ? `cannot run mcle: ${spawnError.message}`
        : child.exitCode !== null
          ? `mcle exited with ${child.exitCode}`
          : Date.now() > deadline ? 'mcle was not ready after 30s' : undefined
      if (why !== undefined) {
        let tail = ''
        try {
          tail = readFileSync(log, 'utf8').slice(-2000)
        } catch {}
        throw new McleError(`${why}\n${tail}`)
      }
      await new Promise((done) => setTimeout(done, 20))
    }
  } catch (e) {
    await stopProcess(spawnError === undefined ? child : undefined, directory)
    throw e
  }
}

async function ready (
  portFile: string, caPath: string, onWarning?: (message: string) => void
): Promise<Client | undefined> {
  try {
    const ports = JSON.parse(readFileSync(portFile, 'utf8')) as Record<string, number | null>
    const wire: Record<string, string> = {}
    for (const [key, name, scheme] of [
      ['kafka', 'MCLE_KAFKA_BOOTSTRAP', ''], ['amqp', 'MCLE_AMQP_ENDPOINT', 'amqp://'],
      ['registry', 'MCLE_REGISTRY', ''], ['dns', 'MCLE_DNS', '']
    ] as const) {
      if (ports[key]) wire[name] = `${scheme}127.0.0.1:${ports[key]}`
    }
    const url = `http://127.0.0.1:${ports['http']}`
    await call(url, 'GET', 'ready', undefined, undefined, 2000)
    return new Client(url, { owned: true, caPath, wire, onWarning })
  } catch {
    return undefined
  }
}

/**
 * Uses a server that is already running. `owned` says that only this test run sends it
 * requests, which lets the assertions judge every call rather than one sandbox.
 */
export async function connect (
  url: string, options: { owned?: boolean, onWarning?: (message: string) => void } = {}
): Promise<Client> {
  const client = new Client(url, options)
  await call(client.url, 'GET', 'ready')
  return client
}
